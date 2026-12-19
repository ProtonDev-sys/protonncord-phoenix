# Platforms

Discord Phoenix is built for six targets: `windows-x64`, `windows-arm64`, `linux-x64`, `linux-arm64`, `macos-x64` and `macos-arm64`. ProtonnCord runs on `windows-x64` today. This page tracks the work for the other five.

## Reading any build offline

`protoncord_hook::Image::open` reads a PE32+, ELF64 or Mach-O executable (thin or universal) from disk and lays it out the way the loader would map it. It handles:

- sections;
- function ranges, from `.pdata` (x64 and ARM64), `.eh_frame_hdr`, or `LC_FUNCTION_STARTS`;
- relocations: PE base relocations, ELF `RELA`/`RELR`, and Mach-O chained fixups.

It runs none of the image's code, so every locator can be checked against every target's Phoenix on one machine. On arm64, `lea_references` follows `adrp`+`add` pairs and the call scan follows `bl`.

Builds are kept at `~/.protonncord/phoenix-builds/<version>/<target>/<executable>`, or wherever `PROTONCORD_PHOENIX_BUILDS` points. Discord publishes them at

```text
https://development.dl2.discordapp.net/distro/phoenix/development/<win|linux|osx>/<x64|arm64>/<version>/full.distro
```

A `.distro` file is a Brotli-compressed tar, so `brotli -d -c full.distro | tar -x` unpacks it. The executable is `files/Discord.exe`, `files/bin/discord-phoenix`, or `files/Discord Phoenix.app/Contents/MacOS/Discord`.

## Checking a Discord update

`cargo test -p protoncord-hook reads_every_target_build` checks that the newest available build of each target is readable. A newer folder containing only one platform does not hide the others.

Run the compatibility check from the repository root on Windows. To check an unpacked candidate alongside your install, set `PROTONCORD_PHOENIX` to its executable for this command. Omit that variable for the usual installed-build check.

```powershell
$env:PROTONCORD_PHOENIX = 'D:\fixtures\candidate\Discord.exe'
cargo test --locked -p protoncord-phoenix-host --lib locates_every_target_build -- --nocapture
Remove-Item Env:PROTONCORD_PHOENIX
```

Discord publishes the newest Phoenix of each channel in a public manifest, `https://updates.discord.com/distributions/phoenix/manifests/latest?channel=canary&platform=win&arch=x64` (and `ptb`, `stable`). Its `full.url` is the whole build in the same `.distro` form, whose SHA-256 is `full.package_sha256`; the executable is `files/Discord.exe` (`DiscordCanary.exe`, `DiscordPTB.exe`) beside `files/ThirdPartyNotices.html`. `curl -sSfL <full.url> | brotli -d | tar -xf - files/DiscordCanary.exe` unpacks a canary build's executable; check the download against `full.package_sha256`.

Changes reach canary days before stable: those of 2.0.101989, on stable from 18 December 2026, were in no canary build of 11 December. Checking each canary build as it comes out leaves time to follow a change before it reaches users. Fixes for builds not yet on stable go to the `canary` branch; once stable ships the change they are checked against the stable build itself, completed, and merged into `main` for a release.

The installed build and an explicit candidate must each pass all checks. If neither is supplied, the newest offline Windows x64 target is the required build. With no images at all the test reports a skip. A nonexistent explicit candidate fails the test.

The test compares fresh and cached plans for every Windows x64 image and checks that reading the Windows reference offline agrees with the Windows loader’s mapping. It also covers earlier Windows releases in the build folders and, when using the default location, versioned folders under `~/.protonncord/phoenix-backup`. Missing features in historical builds are reported without making those releases the support baseline. No Discord code runs.

### Offline results

| Windows x64 build | Sites found | Plan checks passed |
|---|---:|---:|
| 2.0.101989 | 195 of 195 | 81 of 81 |
| 2.0.101652 | 195 of 195 | 81 of 81 |
| 2.0.101321 | 195 of 195 | 81 of 81 |
| 2.0.100863 development | 195 of 195 | 81 of 81 |
| 0.1.0.2498 | 191 of 195 | 76 of 81 |

0.1.0.2498 lacks the settings controls ProtonnCord's pages now use: dropdowns, text fields, the colour picker and sliders. A successful offline plan does not exercise the running client or a signed-in account.

| Other 0.1.0.2498 target | Sites found |
|---|---:|
| macOS x64 | 76 of 195 |
| Windows ARM64 | 37 of 195 |
| Linux x64 | 35 of 195 |
| macOS ARM64 | 28 of 195 |
| Linux ARM64 | 6 of 195 |

These targets remain unsupported. The current implementation depends on Windows x64 layouts and calling conventions.

2498 is checked offline only. Started on a machine with Phoenix installed, it is not a separate test client: on every start it checks the install layout under `%LOCALAPPDATA%\DiscordPhoenix` (a fixed path, not the folder it runs from) and may move that install's files and rewrite its Apps & features entry and a `RunOnce` cleanup; it shares that folder's account, store and single-instance lock with the installed client; and signing a copy in elsewhere would mean handing it the account's token. So `xtask` has no switch to run it.

Still to do outside the locators:

- **Starting inside Phoenix.** Linux needs an `LD_PRELOAD` wrapper (Phoenix ships as `bin/discord-phoenix` plus `lib/discord-phoenix`). macOS needs `DYLD_INSERT_LIBRARIES` on an ad-hoc re-signed copy of the app.
- **Hooks.** Hooking needs `mprotect`/`mmap` on Unix and arm64 trampolines; Apple Silicon also needs W^X handling.
- **The plugin sandbox.** Linux needs namespaces, seccomp and Landlock; macOS needs `sandbox_init`.
- **Platform services:** Keychain / Secret Service instead of DPAPI, the paths, the installer and updates, and the headless test harness.

Nobody working on ProtonnCord has a Mac or ARM hardware, so those targets can only be checked offline.
