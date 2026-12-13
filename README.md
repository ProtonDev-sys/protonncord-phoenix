# ProtonnCord for Discord Phoenix

Plugins and themes for the native Windows Discord Phoenix client.

It adds a **ProtonnCord** section to User Settings with **Plugins**, **Themes** and **Diagnostics** pages, drawn with Phoenix's own components.

## Install

Download `ProtonnCord-Setup.exe` from the [latest release](https://github.com/ProtonDev-sys/protonncord-phoenix/releases/latest) and run it.

- Discord Phoenix has to be installed and to have been started once.
- Windows asks for an administrator once, to route Phoenix's launch through ProtonnCord. Phoenix itself, its signature and its shortcuts are not modified.
- The setup program is not signed, so SmartScreen warns about it.

Run it again to reinstall or uninstall; it is also listed under Windows' installed apps. Uninstalling keeps your plugins, themes and their data unless you tick the box to remove them.

Discord updates normally need no action. ProtonnCord checks the build Discord actually starts and skips features that fail their checks. If you move Discord to another folder, run the setup program again.

### After a Discord update

**ProtonnCord → Diagnostics** shows the running Discord version and any unavailable features. A first launch after an update takes longer while ProtonnCord checks the new build. A rollback to a recent build can reuse that build’s own checked results.

Repeated startup failures can pause ProtonnCord for that build. **Secure Messaging cannot protect sends while ProtonnCord is paused.** If you see that warning, wait for a compatible version before sending anything private. Installed copies can still check for signed updates while paused. Quit Discord from the tray and reopen it to apply a downloaded fix.

If Settings is missing, open `%APPDATA%\ProtonnCord\logs\compatibility.txt`. It lists the build and unavailable features without account information. The adjacent `latest.log` has the technical details.

### Updates

ProtonnCord checks for a newer signed GitHub release about 45 seconds after Discord starts and every six hours after that. To check now, open **ProtonnCord > Diagnostics** and choose **Check for updates**. The release publisher checks for merged changes every four hours while the signing PC is available. When a download is ready, a notification and a banner in **ProtonnCord** settings offer **Restart Discord**. The next launch applies the update. If it could not be installed, **Diagnostics** offers **Retry update**.

On Discord's integrated Windows install, **Ctrl+R** in the main Phoenix window and **Restart Discord** both ask Phoenix to finish writing its account data before starting Discord through its launcher. If you are upgrading from 0.4.6 or earlier, quit Discord from the tray and open it normally once to pick up the fix.

## Plugins and themes

Click a plugin name to open its page. Use **Settings** to change options, **Permissions** to review access and **About** for the full description and version. Click a permission's label or arrow to see the exact sites, files or devices it covers. The switch alone changes access. When a plugin asks for approval, those details are shown automatically. The switch on each tile turns the plugin on or off. You can use your mouse's Back and Forward buttons to revisit ProtonnCord pages.

Choose one, two or three columns above the grid. Search matches words in the name, ID, description and categories. **Clear filters** resets search, category and on/off filters while keeping the layout.

Everything of yours lives in `%APPDATA%\ProtonnCord`:

```text
plugins\<any folder name>\plugin.json + DLL
themes\<any folder name>\theme.json
data\<plugin id>\
logs\latest.log
```

Both folders are watched: drop a folder in, replace a file or flip a switch, and it applies within about half a second. Nothing needs a restart. **Open folder** on each page opens the folder.

- **[Plugin API](docs/plugin-api.md)**: write a plugin in Rust (`protoncord-phoenix-api`) or C and C++ ([protoncord_plugin.h](include/protoncord_plugin.h)).
- **[Themes](docs/themes.md)**: make one in the app with **New theme** on the Themes page, or write its `theme.json`: colours, fonts and background images.
- [Bundled plugins](docs/plugins.md): what ships with the setup program and how to set each up.

Bundled plugins start switched off.

## Safety

- Plugins are native code, but none of it runs inside Phoenix. Each plugin runs in a sandboxed process of its own that cannot read your files, the registry or the clipboard, use the network, start or see other programs, open windows, or see the keyboard or screen. It can do only what the plugin API offers, as far as you allowed.
- Permissions are one general list, the same for every plugin: reading messages, sending them, changing how they are shown, the internet, files, devices and so on. A plugin's page lists the ones it asks for. A plugin that asks for anything stays off until you have seen that list and pressed **Turn on**; you can switch any one permission off later, and a plugin that later asks for more is stopped until you have seen the new list.
- What you allow is still real access: a plugin with **Read messages** reads your messages. Install plugins you trust with what their page lists.
- Themes are data only and cannot run code.
- A plugin that crashes or hangs does not take Phoenix with it.
- A plugin's manifest must match its compiled descriptor exactly, and plugin DLLs can only load dependencies from their own folder or Windows system libraries.

## Building from source

Windows 10 or 11, Rust 1.89 or newer with the MSVC toolchain:

```text
cargo xtask install
```

[Developing ProtonnCord](docs/development.md) covers the layout, what an install consists of, the tests and publishing a release. [Phoenix internals](docs/phoenix-internals.md) and [Secure Messaging in Phoenix](docs/secure-messaging.md) document how the host works.

## License

GPL-3.0-or-later, as declared in [Cargo.toml](Cargo.toml).
