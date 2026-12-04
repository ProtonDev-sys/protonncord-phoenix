# ProtonnCord for Discord Phoenix

A plugin runtime and SDK for the native Windows Discord Phoenix client.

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

## What it changes in Phoenix

- Removes the "This app isn't available to you" account access gate.
- Adds a **ProtonnCord** section to User Settings with **Plugins** and **Themes** pages, drawn with Phoenix's own components.

Every change finds its code by what the code does, validates it, and is skipped if a Phoenix update changes it, so an unknown build degrades to stock Phoenix rather than crashing. Where each change lives is cached per Phoenix build. On Phoenix `0.1.0.2208`, cached pre-entry preparation measured 9 to 11 ms; the first full search measured 380 to 480 ms. A new Phoenix build, host build or startup UI feature combination needs that initial search once.

## Install

Download `ProtonnCord-Setup.exe` from the [latest release](https://github.com/ProtonDev-sys/protonncord-phoenix/releases/latest) and run it. Discord Phoenix has to be installed and to have been started once. Windows asks for an administrator once, for the route below. The setup program is not signed, so SmartScreen warns about it.

Run it again to reinstall or uninstall; it is also listed under Windows' installed apps. Uninstalling keeps your plugins, themes and their data unless you tick the box to remove them.

From source (Windows 10 or 11, Rust 1.89 or newer with the MSVC toolchain):

```text
cargo xtask install
```

Either way installs the same thing:

- A runtime under `%LOCALAPPDATA%\ProtonnCord\runtime\<digest>`, with `runtime\current` naming the one in use and `runtime\route\protoncordw.exe`, a launcher that stays where it is.
- The bundled plugins, in `%APPDATA%\ProtonnCord\plugins`. They start switched off.
- An exact-path IFEO Debugger route for Phoenix that names that launcher. Every normal launch briefly starts it. It creates the original signed `Discord.exe` suspended as its debug child (which is the Windows-supported way to skip recursive IFEO debugger substitution), verifies the child's exact image path, queues the host load, detaches, resumes Phoenix, and exits. There is no resident launcher and no Application Verifier instrumentation.

The route does not modify Phoenix, its Authenticode signature, or any shortcut. Replacing `Discord.exe` at the same path keeps the route across an update. Moving Phoenix to another directory requires reinstalling ProtonnCord so the exact-path filter can be updated. Setting and removing the route require elevation because IFEO is machine-wide. A second IFEO entry is rejected, and a redirected child is terminated before it can execute.

### Updates

ProtonnCord checks this repository's latest release 45 seconds after Discord starts and every six hours. A newer one is downloaded in the background, and a notification and a banner in **ProtonnCord** settings say it is ready, with **Restart Discord** beside it. It is installed by the launcher the next time Discord starts, before Discord does, and needs no administrator: only `runtime\current` changes.

An update is `update.json`, naming a version, a size and a SHA-256, signed with the release key; the host carries the public half ([release.pub](release.pub)) and installs nothing whose signature, size or digest is off, or that is not newer than what is installed. A setup program that fails to install is not fetched again.

To publish one, with the release key in `%USERPROFILE%\.protonncord\release.key` (`cargo xtask release-key` makes a new pair; the key never belongs in the repository):

```text
cargo xtask release
```

That builds `target\dist\ProtonnCord-Setup.exe`, `update.json` and `update.json.sig` and prints the `gh release create` command that uploads the three.

## Plugins and themes

Your plugins, themes, plugin data and logs live in `%APPDATA%\ProtonnCord`:

```text
plugins\<any folder name>\plugin.json + DLL
themes\<any folder name>\theme.json
data\<plugin id>\
logs\latest.log
```

Plugins whose native UI hooks are ready can be hot-swapped: drop a plugin's folder in, replace its DLL with a new build, flip its switch on the Plugins page, or delete its folder, and ProtonnCord loads, reloads or unloads it within about half a second. Each plugin runs in its own sandboxed process, from a private copy of its DLLs, so its folder is never locked and a plugin that crashes or hangs does not take Phoenix with it. The **Open folder** button on each page opens the folder for dragging files in.

To build a plugin from this repository straight into the plugins folder:

```text
cargo xtask plugin diagnostics
```

Plugins start disabled on fresh installs. Upgrades keep each installed plugin's switch setting. Diagnostics is for development and is not in the setup program. Smoke and E2E opt into it in their test homes.

Every Phoenix hook a plugin or theme can use is installed at launch and passes Phoenix's own result through until something uses it, so enabling a plugin or selecting a theme never needs a restart. `logs\latest.log` lists the hooks that were installed.

### Themes

Select an installed theme on the Themes page, or restore Discord's colours there. The themes folder is watched: adding a theme, editing its `theme.json` or replacing its image applies within about half a second.

```json
{
  "name": "Midnight Orchid",
  "description": "Deep purple surfaces",
  "colors": { "background-base-lowest": "#0f0b1a", "text-default": "#ece6ff" },
  "background": { "image": "sky.gif", "fit": "cover", "opacity": 1.0, "dim": 0.3, "surfaces": 0.7 }
}
```

`colors` overrides any of Phoenix's design tokens (`#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`); the two themes in [themes](themes) list every token. `background` is optional and draws an image from the theme's folder behind Phoenix's interface: PNG, JPEG, WebP, BMP or an animated GIF, which plays.

| Key | Values | Default |
| --- | --- | --- |
| `image` | a file inside the theme's folder | required |
| `fit` | `cover`, `contain`, `stretch` or `tile` | `cover` |
| `opacity` | 0 to 1, how strongly the image shows | 1 |
| `dim` | 0 to 1, how much the image is darkened | 0 |
| `surfaces` | 0 to 1, how opaque Phoenix's sidebars, chat and panels stay over the image | 0.75 |

The host lowers the surfaces itself, so a theme with a background need not set any colours, and it lowers them evenly: with `surfaces` at 0.75 the title bar, server list, sidebar and chat each show a quarter of the image, however many layers Phoenix or a gradient client theme paints them in. Text, avatars, controls and cards over the panels stay solid. A background shows in the windows Phoenix fills with its base colour, such as the main window; a window Phoenix leaves see-through gets none.

### Translate

Open **ProtonnCord → Plugins → Translate → Settings** and save your OpenAI API key using **Save from clipboard**. The plugin encrypts saved credentials for your Windows account. `OPENAI_API_KEY` in the Phoenix process environment also works: it is one of the variables Translate's manifest asks to be started with.

Right-click a text message and select **Translate** to display its translation in the message body. Select **Untranslate** to restore the original. Translations are session-local. The selected text goes to the configured provider. Secure Messaging conversations are excluded.

Use **Edit settings file** to change the source language, target language, model, or provider. Defaults are automatic source detection, English output, and the OpenAI model from the original ProtonnCord plugin. Provider values are `openai`, `deepl-free`, `deepl-pro`, `kagi`, and `google`. Google uses your own Cloud Translation API key. Kagi uses a session token. Set `openai_reasoning_effort` to `null` to omit the parameter for models that do not accept it.

### Questify

**ProtonnCord → Plugins → Questify → Settings → Hide Quest Bar** hides the Quest and Bounty bars above the account panel. The preference is saved across launches. Quests remain accessible through Discord's Quest Home.

### NoBlockedMessages

Open **ProtonnCord -> Plugins -> NoBlockedMessages -> Settings** to hide messages from blocked and ignored users completely instead of showing collapsed placeholders. It supports toggling ignored users, notification/unread suppression for collapsed users, AutoMod message exemptions, hiding replies to blocked/ignored users, default-hide vs. override-only mode, and configuring comma-separated override user IDs via the settings file or clipboard. Changes apply live without restarting Phoenix.

## Writing plugins

Rust authors use the `protoncord-phoenix-api` crate and implement its `Plugin` trait; C and C++ authors use [include/protoncord_plugin.h](include/protoncord_plugin.h). See [the API guide](docs/plugin-api.md) and [the diagnostics plugin](native/plugins/diagnostics/src/lib.rs), which tints the Phoenix window border and publishes a settings page.

## Tests

```text
cargo test --workspace
cargo xtask smoke
cargo xtask e2e
cargo xtask setup-check
cargo xtask update-check
cargo xtask startup-time
```

`cargo test` includes a check that every locator still finds its code in the installed Phoenix, without running Phoenix, and the sandbox's own tests, in which a plugin tries every way out of it. The others start a separate Phoenix with a throwaway home under `target\protoncord-test`:

- `smoke` checks startup and hot swapping through the log.
- `e2e` drives the settings UI: it clicks through the pages and switches and drops in plugin and theme folders, checking each result from captures.
- `setup-check` runs the packaged setup program against folders of its own and a stand-in for Discord: what each of its dialogs says, and that closing one changes nothing. It never installs for real.
- `update-check` offers a Phoenix a newer release signed with a key of the test's own and checks that it is fetched, verified and offered in settings.
- `cargo xtask backdrop` checks theme backgrounds from captures: an image and an animated GIF behind the interface, switching between them and clearing the theme, the image showing evenly through the interface at the default `surfaces`, and cards over see-through panels staying solid in a 1920x1080 window. It hovers and scrolls but clicks nothing.
- `cargo xtask shots` checks nothing: it saves captures of the Plugins and Themes pages and of two plugins' settings pages to `target\protoncord-test\shots\captures`, for looking at a change to the settings UI.
- `cargo xtask live-menu` opens Secure Messaging's dialog from the lock in the test conversation and closes it again. `live-messaging`, `live-image` and `live-edit` send and read real messages there, and take its channel ID from `PROTONCORD_LIVE_CHANNEL` or the file `%USERPROFILE%/.protonncord/live-channel`. All four act only in that one conversation.
- `startup-time` compares how long Phoenix takes to show its window with and without ProtonnCord.

These tests run their Phoenix on a desktop of its own that is never shown: nothing appears on your screen or takes focus, and your windows cannot cover it. They post mouse input to it and read it with `PrintWindow` and Windows OCR, so they never use your mouse or keyboard; set `PROTONCORD_TEST_VISIBLE=1` to watch one on your own desktop instead. Under a test the host (`test_input.rs`) keeps Phoenix treating the posted mouse as the real one. The machine's Discord account must be signed in to Phoenix.

## Secure Messaging

The Rust [Secure Messaging core](native/secure-messaging-pcem/src/lib.rs) ports public-key announcements, fingerprint verification and encrypted text from [ProtonnCord](https://github.com/ProtonDev-sys/ProtonnCord/tree/71b163eafdc345d9da769f219ad970b217aab431/src/equicordplugins/secureMessaging.desktop). It writes PCEM3 and reads PCEM1, PCEM2 and PCEM3.

Verified history can render safe local link cards from authenticated plaintext and download encrypted attachment bundles from Discord's CDN. Downloads are bound to the expected channel, attachment ID, opaque filename, authenticated metadata, size and MIME limits before any preview or export. Partial, reordered, mixed-retry, tampered and cancelled transfers fail closed.

The Rust PCEM crate contains a transport-agnostic outbound upload transaction with typed reserve, credential-free PUT and commit stages, operation binding, context revalidation, deadlines, cancellation and ambiguous-commit handling. Its fake transports cover stage failures and malformed reservations. The host's `post_file` runs it against Discord with the signed-in session; protected conversations never fall back to plaintext attachments.

## Safety

- Plugins are native code, but none of it runs inside Phoenix. Each plugin runs in a sandboxed process of its own that cannot read your files, the registry or the clipboard, use the network, start or see other programs, open windows, or see the keyboard or screen. It can do only what the plugin API offers, as far as you allowed.
- Permissions are one general list, the same for every plugin: reading messages, sending them, changing how they are shown, the internet, files, devices and so on. A plugin's page lists the ones it asks for, each with a switch and with the sites, files and devices it names. A plugin that asks for anything stays off until you have seen that list and pressed **Turn on**; you can switch any one permission off later. A plugin that later asks for more is stopped until you have seen the new list.
- What you allow is still real access: a plugin with **Read messages** reads your messages. Install plugins you trust with what their page lists.
- Updates are installed only when signed with this repository's release key.
- A plugin's manifest must match its compiled descriptor exactly.
- Plugin DLLs can only load dependencies from their own folder or Windows system libraries.
