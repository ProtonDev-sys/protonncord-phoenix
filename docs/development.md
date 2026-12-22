# Developing ProtonnCord

Windows 10 or 11, Rust 1.89 or newer with the MSVC toolchain. Everything is driven by `cargo xtask`.

## Layout

```text
native/launcher         Windows launcher and test fixture
native/installer        ProtonnCord-Setup.exe: install, update and uninstall
native/host             the host DLL: settings pages, plugin manager, built-in changes
native/hook             reads, patches and hooks the mapped Phoenix image
native/plugin-api       the Rust plugin SDK (include/protoncord_plugin.h for C and C++)
native/sandbox          protoncord-plugin.exe: the sandboxed process each plugin runs in
native/plugins/*        bundled plugins
native/secure-messaging-pcem the Secure Messaging (PCEM) protocol core
xtask                   cargo xtask: build, install and test
```

How the host finds its way around Phoenix is written up in [Phoenix internals](phoenix-internals.md).

## Build and install

```text
cargo xtask install
cargo xtask plugin translate
```

`install` builds everything and installs it as the setup program does. `plugin <name>` builds `native/plugins/<name>` straight into the plugins folder; a running ProtonnCord reloads it.

## Compatibility across Discord updates

Setup follows the version in Discord’s install state, including a rollback. If that hint is missing or incomplete, it tries version folders in descending numeric order. It checks the file length against the executable headers, so a later folder containing only part of the file cannot hide the previous build.

At startup the host identifies the **running** executable. The cache key includes its image header, both executable and host paths, and their file sizes and modification times. The paths contribute to a digest and are absent from the saved key. Stable, PTB, Canary and rollbacks can coexist. Missing file identity disables cache reuse.

- On a cache hit the host checks the record checksum, build, feature selection, field order and locations. It then runs the feature checks against the live image again. The theme and composer checks use the saved lookup locations and verify their contents again. This avoids two whole-image searches on recent builds.
- The entry also keeps what each check found when it searched the image (callers, loads of a string, byte patterns). On a cache hit each remembered place is read again and must still hold what was found there; nothing is searched for. `latest.log` says how a start went: `prepared Discord … in 14 ms (Verified cache: …, 0 searches of the image)`, then the time and memory each step added and the slowest checks and installs.
- A build is looked at before its first start, so the search is not part of any start. The running host watches Discord’s install state and, when an update has been put in place, has `protoncordw --prepare <host> <Discord.exe>` map the new executable without running any of it, search it, and write its cache entry, at low priority. The setup program does the same for a new host after an install, and a host that has fetched its own update has that setup program do it (`--prepare`). Whatever goes wrong there costs only the time: the first start then searches for itself.
- A damaged entry, a changed check result or a crash triggers fresh discovery. An unchanged missing feature can use the cache on the next launch. Incomplete entries are retried on the first launch after 24 hours. A different build gets an independent check.
- A Rust panic during an individual read-only feature check reports that feature as unavailable. A shared preparation failure pauses the host. Native crashes are handled on a subsequent start. The crash guard can disable an implicated feature or pause integration after a host crash or two consecutive failed starts. An unfinished preparation counts even if the client produced no dump. An ordinary exit after preparation breaks the sequence, even if the client never showed a window.
- The worker retains up to eight recent records of each kind under `%LOCALAPPDATA%\ProtonnCord\cache` and `state`. A rollback can recover both its original results and restrictions. Discord manages its own recovery counter. The installed host starts its signed update worker independently of feature, window and plugin availability.

Use [the offline compatibility matrix](platforms.md#checking-a-discord-update) to check an upcoming build without running it. For a local support report see `%APPDATA%\ProtonnCord\logs\compatibility.txt`. It reports startup checks, not a guarantee of live behaviour. Use `latest.log` for failure reasons.

## What an install is

- A runtime under `%LOCALAPPDATA%\ProtonnCord\runtime\<digest>`, with `runtime\current` naming the one in use and `runtime\route\protoncordw.exe`, a launcher that stays where it is.
- The bundled plugins, in `%APPDATA%\ProtonnCord\plugins`. They start switched off; upgrades keep each installed plugin's switch setting.
- An IFEO Debugger route that names that launcher, set where Windows starts Discord:
  - Discord's own install (`%LOCALAPPDATA%\Discord`, and PTB and Canary) keeps each Phoenix build in a folder of its own, `phoenix-<version>`, and starts the current one from a launcher at the install's root, which its updates keep in place. The route is on that launcher's exact path (filter `ProtonnCordLauncher`). `protoncordw --ifeo-launcher` runs the launcher as its debuggee, which makes every process the launcher starts a debuggee too, reported before any of its code runs. The Phoenix build it starts (from the same install, and not one of Phoenix's helpers) is held, has the host load queued on its first thread, and is let go; anything else is let go at once, and the launcher once Phoenix is found. Executables beside the launcher (its updater) are followed too, for at most five minutes.
  - The standalone build (`%LOCALAPPDATA%\DiscordPhoenix\app`) keeps one folder, and the route is on Phoenix's exact path (filter `ProtonnCordPhoenix`). `protoncordw --ifeo` creates the original signed executable suspended as its debug child (which is the Windows-supported way to skip recursive IFEO debugger substitution), verifies the child's exact image path, queues the host load, detaches, resumes Phoenix, and exits.

  There is no resident launcher and no Application Verifier instrumentation.

The route does not modify Phoenix, its Authenticode signature, or any shortcut. A Discord update needs nothing: the launcher stays where it is, and the next start finds the new build. Moving Discord to another directory requires reinstalling ProtonnCord so the exact-path filter can be updated. Setting and removing the route require elevation because IFEO is machine-wide; setting it while elevated also removes ProtonnCord routes that name a file that is gone and, for Discord's own install, the routes on its builds that the launcher's replaces. A filter another path still owns is not taken over, and a redirected child is terminated before it can execute.

Nothing in it needs the Visual C++ redistributable: `.cargo/config.toml` links the C runtime in and takes the Universal CRT from Windows. A build with `RUSTFLAGS` of its own loses that, so packaging refuses a program that asks for `vcruntime140.dll` or `msvcp140.dll`. The host loads the libraries only some features use (file dialogs, Direct2D, GDI+, codecs, USB) when they are first called (`native/host/build.rs`).

## Restarting the integrated Windows client

On Phoenix 2.0.101321 the built-in Ctrl+R restart starts the versioned executable directly. That bypasses the root launcher. ProtonnCord handles Ctrl+R in the main window using its existing shortcut dispatcher, even with all plugins disabled. The shortcut and the settings button share one restart request. The launcher verifies the process, asks the installed Phoenix build to quit with `--phoenix-setup-quit`, waits up to 30 seconds for shutdown, then starts Discord from the root launcher. A timeout leaves the client alone. The installer uses the same path for a running integrated client.

The integration test in `native/launcher/tests/update_route.rs` uses a stand-in that acknowledges shutdown after flushing. Run `cargo test -p protoncord-launcher --test update_route` to check the restart and update sequence without closing a real client.

## Releases

An update is `update.json`, naming a version, a size and a SHA-256, signed with the release key; the host carries the public half ([release.pub](../release.pub)) and installs nothing whose signature, size or digest is off, or that is not newer than what is installed. A setup program that fails to install is not fetched again.

To publish one, with the release key in `%USERPROFILE%\.protonncord\release.key` (`cargo xtask release-key` makes a new pair; the key never belongs in the repository):

```text
cargo xtask release
```

That builds `target\dist\ProtonnCord-Setup.exe`, `update.json` and `update.json.sig` and prints the `gh release create` command that uploads the three.

### Four-hour Windows publisher

On the signing PC, run `powershell -NoProfile -File scripts\install-publisher.ps1` once as the account with the existing release key, Git, GitHub CLI authenticated for this repository, Python 3.11+ and the Rust build environment. It copies the publisher into `%USERPROFILE%\.protonncord` and registers **ProtonnCord Phoenix Release** in Task Scheduler. Run the installer again to adopt publisher changes. The account must be logged in. Missed runs can start when the PC is available again.

Every four hours it checks the latest stable tag against main. Once a PR has merged since that tag, it builds all of main in a temporary clone, including any direct commits. Treat a merge as permission to run the code on the signing PC and ship it. It never merges PRs. It uses the next patch version or a higher version already in Cargo.toml. Automatic bumps apply only to the build copy. The tag points at the main commit, so use the tag version when reproducing that build.

The publisher runs workspace tests, packages and signs with xtask, checks the installer hash, and checks main and the latest release again before uploading. If either moved, the next run starts over. See `%USERPROFILE%\.protonncord\publish-phoenix.log` for results. Disable the task with `Disable-ScheduledTask -TaskName 'ProtonnCord Phoenix Release'`. Run `python -B scripts/test_publish.py` to exercise the release decisions without uploading.

## Tests

```text
cargo test --workspace
cargo xtask smoke
cargo xtask e2e
cargo xtask setup-check
cargo xtask update-check
cargo xtask startup-time
cargo xtask memory
```

`cargo test` includes a check that every locator still finds its code in the installed Phoenix, without running Phoenix, and the sandbox's own tests, in which a plugin tries every way out of it. The others start a separate Phoenix with a throwaway home under `target\protoncord-test`:

- `smoke` checks startup and hot swapping through the log.
- `e2e` drives the settings UI: it clicks through the pages and switches and drops in plugin and theme folders, checking each result from captures. Theme files that cannot be used (JSON that ends too early, no name, a colour that is not one, a CSS theme, a damaged image) must each be listed with why, and go when taken out. It checks that a plugin's page keeps its settings while the plugin is off and that a switch changed then reaches the plugin when it starts, and that the Developer page lists every hook as installed and its runtime checks pass.
- `setup-check` runs the packaged setup program against folders of its own and a stand-in for Discord: what each of its dialogs says, and that closing one changes nothing. It never installs for real.
- `update-check` offers a Phoenix a newer release signed with a key of the test's own and checks that it is fetched, verified and offered in settings.
- `startup-time [runs]` compares how long Phoenix takes to show its window with and without ProtonnCord, five starts of each in turn unless told otherwise. It looks at the build first, as an install does, and fails if a start still had to search it. Other work on the PC moves both numbers, so compare two versions back to back.
- `memory [plugin ...]` compares what Phoenix, and the plugins' own processes, hold without ProtonnCord, with it, and with those plugins on. Phoenix's own use varies by tens of megabytes between starts.
- `cargo xtask backdrop` checks theme backgrounds from captures: an image and an animated GIF behind the interface, switching between them and clearing the theme, the image showing evenly through the interface at the default `surfaces`, cards over see-through panels staying solid in a 1920x1080 window, and a damaged image leaving no earlier image behind. It hovers and scrolls but clicks nothing. It then runs `looks`.
- `cargo xtask looks` checks what themes do besides an image, from the flat pixels of captures: a theme's surface colours and its `panels` colour painting the panels of the account's gradient client theme, `saturation` 0 leaving the interface grey, `base` light making it light, `fonts` redrawing the text and clearing them putting every glyph back, and choosing, switching and clearing themes live leaving nothing behind.
- `cargo xtask themes [theme ...]` saves captures of every kind of surface under Discord's own look (`discord`) and each bundled theme, or those named, to `target\protoncord-test\themes\captures`, for looking at: the home view with the title bar, server list and account panel, a tooltip, a scrollbar, a dialog, the account's pop-out, the test conversation with a message's hover bar and menu, the reply bar, a selection, focus rings, the voice panel, and User Settings with the Themes page. It sends nothing. The voice panel is that of a call Discord never hears of: the command that would start it leaves saying only that this Phoenix is in no call, and the requests that ring are stopped (`native/host/src/test_account.rs`). `cargo xtask themes plain` does the tour with Phoenix drawing its standard theme, for an account that has one of Discord's gradient client themes; the account's settings are neither changed nor written. For each theme it then edits the theme's `theme.json` and puts it back while capturing as fast as it can, and reports how much of the window any frame showed that was in neither the frame before nor the frame after: a flicker. `cargo xtask themes keys` rewrites Midnight Orchid with `radius` 0 and 3, `shadows` "none" and red, and `text-size` 1.4 and 0.8 in turn, live, and checks that each changes the home view or the account pop-out from captures, that text stays readable without shadows, and that `text-size` 5 puts "text-size must be from 0.5 to 2" on the theme's card.
- `cargo xtask theme-editor` makes a theme with **New theme** and changes it with the editor's own controls, checking each change against the theme's `theme.json` and the window: a name and a colour typed, a colour's sliders clicked and dragged (shown while held, saved when let go), a colour found by the search and reset, a number's slider, a font from a dropdown, an image chosen in Windows' file dialog. It then duplicates the theme from its card, removes the copy (which goes to the Recycle Bin), imports a theme from a file, and remakes Aurora from three colours.
- `cargo xtask shots` saves captures of the Plugins, Themes and Diagnostics pages, of plugins' settings pages on and off, and of Phoenix in the Christmas Cat theme to `target\protoncord-test\shots\captures`, for looking at a change to the settings UI. It checks one thing: that a plugin's page keeps its settings while a permission change restarts the plugin.
- `cargo xtask live-menu` opens Secure Messaging's dialog from the lock in the test conversation and checks that it dims the whole window, keeps clicks and the wheel from what is under it, and leaves the title bar working; that a server's text channel has no lock (it opens one by clicking only the server's icon, as the server checks do); then, with a test plugin's longer menu in the smallest window, that the dialog scrolls. It sends nothing.
- `cargo xtask live-translate` opens Translate's menu beside the message box in the test conversation, picks Spanish to send in and German to read in from its dropdowns and turns sending on; sends one line in English and checks it arrives in Spanish; then translates a message from its right-click menu, checks that its words change at once, and untranslates it.
- `cargo xtask live-open [plugin ...]` opens the test conversation with only those bundled plugins switched on and says whether Phoenix loaded its messages; nothing is typed.
- `cargo xtask live-mcp` starts DiscordMCP in a test Phoenix, then starts the tool server as it was installed beside the plugin (`protonncord-discord-mcp.exe`) and speaks MCP to it as an AI tool would (`xtask/src/mcp.rs`). It lists servers and DMs, reads and searches, sends a message of its own with a file in the test conversation (found by name), waits for it as an event, edits it, reacts to it, downloads the file back and deletes it, reads the server bar, and checks that an action whose switch is off is refused. It prints counts only. `cargo test -p protonncord-discord-mcp` runs the server's own tests against a stand-in for the plugin, with no Discord and no network.
- `cargo xtask live-soak [lines]` sends lines in the test conversation with no plugin on and fails if Discord answered any of Phoenix's requests 401, by Phoenix's own log. Until 0.4.0 it did now and then (Phoenix showed "Messages Failed to Load", or a sent line in red): Phoenix 2.0.100863 gave its request builder a fifth argument, whether to leave out the client's own headers, and the host's hook passed on four, so some requests went without the account's authorization. `protoncord_hook::hook` now refuses a hook whose function reads more arguments than the detour passes on; make detours with `protoncord_hook::detour!(function, count)`.
- `live-messaging`, `live-image` and `live-edit` send and read real messages in the test conversation, and take its channel ID from `PROTONCORD_LIVE_CHANNEL` or the file `%USERPROFILE%/.protonncord/live-channel`. Like `live-translate`, they act only in that one conversation; `live-menu` also only opens a server's channel, as above.
- `cargo xtask plugin-check <folder>` installs one catalogue plugin alone, approved and on, does what its check does in the window, and waits for the log lines that show it working (the checks are in `xtask/src/catalogue.rs`). `silent-typing` types in the test conversation without sending; `requests-check`, a test plugin, stops the requests that send messages and checks that a line sent in the test conversation fails with Phoenix's "could not be delivered". `no-f1` presses F1, with Phoenix's shell opens refused and logged, then switches the plugin off and presses it again, which must open help; `title` reads the window title before and after switching the plugin off; `always-trust` sends a masked link to example.org in the test conversation and clicks it, which must open it at once (refused by the probe), then switches the plugin off and clicks it again, which must show "Leaving Discord" and open nothing; `no-system-badge` waits for Phoenix to badge the taskbar button for the test account's unread mentions, which the tweak must take away; `custom-idle` waits for Phoenix's ten-second read of the last input to reach the tweak; `disable-call-idle` makes no call: it waits for the idle call end to be changed, switches the plugin off and waits for it to be changed back; `multi-voice` makes none either: it waits for the join to be changed, switches the plugin off and waits for it to be changed back; `no-rpc` reads the test Phoenix's own RPC port and pipe from its log (never another Discord's), and checks that neither answers with the plugin on and both do once it is off; `platform-spoofer` waits for Phoenix to build its client properties with the plugin's platform when it connects; `middle-click-tweaks` sends a link to example.org in the test conversation and middle-clicks it, which must open nothing, then switches the plugin off and middle-clicks it again, which must open it (refused by the probe). The checks of plugins that copy (`copy-message-timestamp`, `view-raw`, `base-decoder`) right-click a sent line, click the plugin's item, and read the clipboard back. The hidden desktop shares your clipboard, so they save what is on it first and put it back when they end. `hide-messages`, `reveal-all-spoilers` and `hide-attachments` pick their item the same way and read the chat back: the line gone, the spoiler readable, and the image under a line with a link to Discord's default avatar gone and back (measured by its colour); `unsuppress-embeds` picks **Suppress Embeds** and then **Unsuppress Embeds** on such a line and measures the embed gone and back; `image-link` sends only a link to that image and reads the link. When Phoenix shows older messages after the image loads, they click Jump to Present first. `export-messages` types a path in the captures folder into the Save As dialog, reads the box back before saving (so nothing lands in a folder of yours), and reads the file; `auto-codeblock-language` sends a code block on one line and counts the coloured pixels on its row. The checks of plugins that need server roles (`show-roles-in-chat`, `more-user-tags`, `role-color-everywhere`) open a text channel of a server the account is already in and only read it: they hover the server list from the line under Direct Messages down (never the unread DMs above it), reading each icon's tooltip, click the server named by `PROTONCORD_LIVE_SERVER` or the file `%USERPROFILE%/.protonncord/live-server` (else the first that is not a folder), and go on only if the window's title then names a text channel (`live::open_server_channel`). Phoenix opens the channel last read there. Nothing is typed, sent or reacted in the server, folders are never opened, and nothing else is clicked. `show-roles-in-chat` and `more-user-tags` read a role or tag the plugin logged on an author line; `role-color-everywhere` checks the roles' colours agree with the ones Phoenix gives names. `more-user-tags`, `platform-indicators` and `show-timeout-duration` also widen the window and show the channel's member list with its button in the channel's header, only if it was hidden, and hide it again; they read a tag or the time left after a name (`show-timeout-duration` with `PROTONCORD_PROBE_TIMEOUT`, which gives every member a timeout, as nobody may be timed out for real). Without a server named, the member list checks (these three, `show-song-name` and `better-activities`) go on down the server list, up to six servers, until a list shows what the plugin drew: a big server's list may show only a bot or two, with names too long for a tag to fit, and the test account's own name may be drawn in a font the OCR cannot read. Each server is only opened and read, as above. `cargo xtask run <seconds> [plugin=<folder> ...] [NAME=value ...]` starts such a Phoenix for looking around.

Every command that starts a test Phoenix builds the workspace first. When the runtime and plugins were built on another machine and their `.dll` and `.exe` files copied into `target\release`, set `PROTONCORD_PREBUILT=1` and run `target\release\xtask.exe` (built there too) directly: nothing is compiled here, and the files in `target\release` are used as they are.

These tests run their Phoenix on a desktop of its own that is never shown: nothing appears on your screen or takes focus, and your windows cannot cover it. They post mouse input to it and read it with `PrintWindow` and Windows OCR, so they never use your mouse or keyboard; set `PROTONCORD_TEST_VISIBLE=1` to watch one on your own desktop instead. Under a test the host (`test_input.rs`) keeps Phoenix treating the posted mouse as the real one. The machine's Discord account must be signed in to Phoenix.
