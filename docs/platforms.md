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

Two tests use these builds:

- `cargo test -p protoncord-hook reads_every_target_build` checks that each build is read correctly.
- `cargo test -p protoncord-phoenix-host --lib locates_every_target_build -- --nocapture` prints which sites each build's locators find. For `windows-x64` it also checks that reading the file offline gives exactly the sites the Windows loader's mapping gives.

## Status (Phoenix 0.1.0.2498)

| Target | Sites found | What stands in the way |
|---|---|---|
| windows-x64 | 94 of 99 | the message row (`row_body.rs`) no longer prepares the message itself: it takes the `PreparedMessage` from a cache through a trait object, and the content builder is reached through a function table. Secure Messaging's row projection (`translation_row`, `translation_content`, `message_clone`, `arc_message_new`, `arc_prepared_new`) needs that path worked out; every other feature's checks pass |
| macos-x64 | 49 of 99 | code laid out for the System V calling convention; the Windows-only tweaks have nothing to find |
| linux-x64 | 18 of 99 | the same as macos-x64 |
| windows-arm64 | 17 of 99 | locators decode x86-64 only; arm64 code also reaches strings through `&str` tables rather than direct address loads |
| macos-arm64 | 16 of 99 | the same as windows-arm64 |
| linux-arm64 | 0 of 99 | the same as windows-arm64 |

The installed Phoenix (2208 at the time of writing) finds all 99 and passes every check; `locates_every_target_build` fails if it does not.

Still to do outside the locators:

- **Starting inside Phoenix.** Linux needs an `LD_PRELOAD` wrapper (Phoenix ships as `bin/discord-phoenix` plus `lib/discord-phoenix`). macOS needs `DYLD_INSERT_LIBRARIES` on an ad-hoc re-signed copy of the app.
- **Hooks.** Hooking needs `mprotect`/`mmap` on Unix and arm64 trampolines; Apple Silicon also needs W^X handling.
- **The plugin sandbox.** Linux needs namespaces, seccomp and Landlock; macOS needs `sandbox_init`.
- **Platform services:** Keychain / Secret Service instead of DPAPI, the paths, the installer and updates, and the headless test harness.

Nobody working on ProtonnCord has a Mac or ARM hardware, so those targets can only be checked offline.
