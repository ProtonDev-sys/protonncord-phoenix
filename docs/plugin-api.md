# ProtonnCord plugin API v1.9

The runtime loads native 64-bit Windows plugins from `%APPDATA%\ProtonnCord\plugins`. Each plugin has its own folder, of any name, containing `plugin.json` and its DLLs. The host parses and validates the manifest before any of the plugin's code runs, and that code never runs inside Discord: every plugin gets a sandboxed process of its own (see [Sandbox and permissions](#sandbox-and-permissions)).

## ABI contract

- The only required export is `protoncord_plugin_query_v1`.
- All boundary structs are C-compatible, size-tagged, and append-only within ABI major 1. Host ABI 1.9 loads plugins built for ABI 1.0 through 1.9.
- Shared types: `pc_id` (Discord snowflake), `pc_handle` (opaque owner-scoped handle; `0` is invalid), `pc_op` (async operation or timer handle; `0` is invalid), `pc_str` (borrowed UTF-8 span, not NUL-terminated), `pc_bytes` (borrowed byte span), and `pc_drop_fn` (optional one-shot destructor).
- Inputs are borrowed for the duration of a call; anything kept must be copied or retained. Plugins never free host memory and the host never frees plugin memory.
- A panic, C++ exception, or SEH fault must never cross the ABI. The Rust SDK catches panics (including panics while dropping the caught payload) in lifecycle calls and all callback trampolines, returning `PC_PLUGIN_PANICKED`; panic recovery requires building plugin DLLs with `panic = "unwind"` (the workspace default). C and C++ plugins must provide their own guards.
- `query`, `init`, `start`, `stop`, and `destroy` run in the plugin's own process, serialized for each plugin generation on one thread there, with bounded host timeouts. A plugin that does not answer in time, crashes, or goes over its memory limit (1 GiB) has its process ended: Phoenix carries on, every host call that was waiting on the plugin returns, and the plugin shows as `faulted` with the reason. A plugin can keep Phoenix's UI thread waiting for at most three seconds. Do no blocking work in `DllMain`. A failed `start` runs the same drain sequence followed by `stop`; only `PC_OK` from `stop` confirms plugin activity ended and allows `destroy`.

The canonical C layout is [include/protoncord_plugin.h](../include/protoncord_plugin.h). Rust plugins should depend on `native/plugin-api` and use `Plugin` plus `export_plugin!`; [the tests' diagnostics plugin](../xtask/fixtures/diagnostics/src/lib.rs) exercises every ABI 1.2 interface.

## Sandbox and permissions

A plugin is a DLL, loaded by `protoncord-plugin.exe`, one process a plugin. That process runs in a Windows AppContainer of its own with no capabilities, opted out of what Windows opens to every app container, with win32k switched off, inside a job that allows one process and ends with Phoenix. What that leaves a plugin:

- **Files**: its own data folder (`data_dir`) to read and write, and its own DLLs to read. Not the user's files, not other plugins' folders, not Discord's. `<data_dir>/storage`, where the host keeps `protoncord.storage`, is the host's alone. It can list the folders programs are installed in, which Windows opens to every sandboxed program; nothing of the user's is kept there.
- **Network**: none. No sockets, not even to this PC, and no named pipes or shares.
- **Processes**: none. It cannot start a program, or see or open another process, Discord included.
- **Desktop**: none. `user32`, `gdiplus`, `shell32`, `ole32` and `comdlg32` do not load, so there are no windows, no clipboard, no keyboard or screen to read. A plugin DLL that links against them fails to load.
- **Code**: only what its DLLs were built with. It cannot make memory executable or change its own code, so a just-in-time compiler or a library that patches functions does not work in a plugin, and it cannot load a DLL it wrote into its data folder.
- **Registry**: none, the user's part of it included.
- **Windows' data protection**: none. `CryptProtectData` and `CryptUnprotectData` fail in the sandbox; `protoncord.secrets` and `protoncord.desktop` do it in the host.
- **Environment**: `SystemRoot` and its own `LOCALAPPDATA`, plus the variables it was approved for.
- **The plugin API**: every function is a message to the host, which does the work, checked against what the user allowed. The host treats everything a plugin sends as untrusted data: a malformed message ends the plugin, and a plugin gets at most 1088 MiB of the host's memory for what it sends, 64 links to the host, 1024 handlers and 1024 tasks.

The process is separate on purpose. Code loaded into Discord's own process shares its memory, its handles and the account's token, and nothing can take those away from it again; a process boundary is the only thing Windows enforces.

The sandbox does not limit how much a plugin writes into its own data folder.

### Permissions

`capabilities` names the interfaces a plugin uses. They are plumbing: never shown, and they allow nothing by themselves. What a plugin may do is its `permissions`, drawn from one list that is the same for every plugin, and each API function checks the ones it needs.

```json
"capabilities": ["messaging", "settings", "tasks", "net", "desktop", "devices"],
"permissions": {
  "messages": ["read", "send", "display"],
  "account": ["identity"],
  "net": ["api.example.com"],
  "desktop": ["clipboard", "dialogs", "save"],
  "read": ["%APPDATA%\\Example\\export.json", "%EXAMPLE_HOME%\\data"],
  "environment": ["EXAMPLE_API_KEY", "EXAMPLE_HOME"],
  "security_key": ["example.com"],
  "usb": ["1209:53c1"],
  "run": ["claude"]
}
```

| Entry | Shown as | Allows |
|---|---|---|
| `messages: read` | Read messages | Read messages in the conversations the user opens, and their history. |
| `messages: read_selected` | Read picked messages | Be given the one message the user uses the plugin on. `read` includes it. |
| `messages: send` | Send messages | Post messages as the user. |
| `messages: rewrite` | Outgoing messages | Change what the user sends or edits before it leaves, and hold a conversation to that. |
| `messages: display` | Message display | Change how messages are shown to the user. |
| `messages: hide` | Hide messages | Take messages out of chat. |
| `messages: files` | Attachments | Read and send attachments, with the permission for the message they belong to. |
| `messages: manage` | Manage messages | Pin and unpin messages as the user. |
| `account: identity` | Identity | Learn which account is signed in. |
| `account: conversations` | Conversations | Learn who is in a conversation. |
| `account: profiles` | Profiles | See the profiles you open. |
| `account: friends` | Friends | Make, list and revoke the account's friend invites. |
| `account: activity` | Activity | Learn what the account is listening to on Spotify. |
| `account: expressions` | Favourites | See the account's favourite GIFs, emojis and stickers, and a server's own emojis and stickers. |
| `account: sessions` | Sessions | See the devices signed in to the account: their system, app and rough place. Nothing can sign one out. |
| `api: quests` | Discord API | Make requests as the user to the quest routes. |
| `api: any` | Discord API | Make any request as the user, except the ones that sign in, change what keeps the account theirs, or spend money. |
| `discord: interface` | Interface | Add to Discord's interface or take parts of it away. |
| `discord: notifications` | Notifications | Show notifications and play sounds. |
| `discord: connections` | Connections | Change how linked accounts work. |
| `discord: requests` | Requests | Change or stop what Discord sends to its servers. |
| `net` | Internet | HTTPS requests to exactly these hosts. Whole public names only: no wildcards, no addresses, no single-label names. |
| `desktop: clipboard` | Clipboard | Read the clipboard's text or put text on it, within five seconds of a click on something of the plugin's. |
| `desktop: dialogs` | Windows | Show its own windows. |
| `desktop: save` | Save files | Save a file where the user chooses. |
| `desktop: links` | Open links | Open a web link (`http` or `https`) in the browser, within five seconds of a click on something of the plugin's. |
| `desktop: protected` | Windows encryption | Have Windows encrypt data for the user's account, and decrypt what it encrypted for that account, whichever program asked. |
| `desktop: edit` | not shown | Open one of the plugin's own files in Notepad. Always allowed. |
| `read` | Files | Read these files, or files in these folders. A whole path on a drive, or one starting with `%VARIABLE%`; an entry whose variable is not set allows nothing. |
| `environment` | Environment | Be started with these environment variables, copied from Phoenix's. Uppercase names; not `PATH`, `TEMP`, `TMP`, `SYSTEMROOT` or `LOCALAPPDATA`. |
| `security_key` | Security key | Ask a security key for a WebAuthn assertion for these relying parties. |
| `usb` | USB | Open these WinUSB devices, each `vendor:product` in lowercase hexadecimal. |
| `run` | Programs | Run these programs on this PC, as the user and outside the sandbox, and read what they print: the user's own, or a copy the plugin installs in its own folder. Each is a bare name, as typed in a console (`claude`, not `claude.exe` or a path): lowercase letters, digits, `-`, `_` and `.`. |

A manifest whose `permissions` are malformed or name something that is not on the list is refused before any code runs, and so is one that lists `net`, `desktop` or `read`, `security_key` or `usb`, or `run`, without the `net`, `desktop` or `devices` capability that carries it. A function called without a permission it needs returns `PC_DENIED`; each interface's section below says which it needs.

**Allowing.** A plugin's page in **ProtonnCord → Plugins** lists what it asks for under **Permissions**, a switch beside each, with the sites, files, variables and devices exactly as the manifest names them. A plugin that asks for anything is off until the user has seen that list: switching it on opens the list, and **Turn on** there allows what is switched on and starts it. Any permission can be switched off later; the plugin restarts without it and the functions that need it return `PC_DENIED`. A plugin that asks for nothing switches on directly. What was allowed is kept in `data/protoncord-host/permissions.json`, which no plugin can reach. A plugin copied into the folder with `"enabled": true` does not start until it has been turned on that way, and an update that asks for more stops the plugin until the user has seen the new list; asking for the same or less needs nothing. `cargo xtask install` allows what the plugins it installs ask for; the setup program does not.

## Registration ownership and hot unload

Every registration a plugin makes (tasks, timers, open transactions, settings pages, and future hooks) belongs to its instance generation. When a plugin is disabled, removed, or replaced:

1. The host tombstones the instance generation and stops admitting new calls or callbacks for it (new operations return `PC_INVALID_STATE`).
2. The host revokes host-side registrations (such as its settings page) and cancels all pending tasks and timers.
3. The host drains all in-flight callbacks and `drop_user` destructors up to a drain timeout. No task or timer callback runs after drain completes.
4. If everything drains cleanly, the host rolls back any leaked transactions, calls `stop` (where logging, `window.reset_border_color`, and idempotent handle teardown remain permitted), and only when `stop` returns `PC_OK` calls `destroy`. It then ends the plugin's process and releases the host tables.
5. A plugin that keeps the host waiting past the drain timeout, or does not answer a lifecycle call in time, has its process ended, which returns every call that was waiting on it. Unlike a DLL inside Discord, a plugin's process can always be ended, whatever it is doing. If `stop` returns an error or panics, the host does not call `destroy`; it revokes the plugin's storage (releasing idle writer locks so other Phoenix instances are not blocked), reports the plugin as `faulted`, and continues reconciling other plugins.

## Manifest

```json
{
  "id": "example.plugin",
  "name": "Example Plugin",
  "version": "1.0.0",
  "library": "example_plugin.dll",
  "abi_major": 1,
  "min_abi_minor": 2,
  "enabled": true,
  "capabilities": ["window", "settings", "features", "tasks", "storage", "secrets"],
  "permissions": {},
  "description": "One sentence about what the plugin does.",
  "authors": ["Your Name"],
  "tags": ["Utility"]
}
```

`description`, `authors` and `permissions` are optional (see [Sandbox and permissions](#sandbox-and-permissions) for the last): the description is shown on the plugin's tile in **ProtonnCord → Plugins**, cut off after two lines (about 80 characters), and the version and authors at the foot of its page. A plugin can live in a folder of any name under `plugins`; if two folders declare the same `id`, only the first, by folder name, loads. IDs use lowercase ASCII letters, digits, dots, and hyphens. The compiled descriptor must exactly match the manifest identity and capability list.

`tags` is optional too: one to three of Equicord's plugin tags, such as `["Chat", "Utility"]`, for the Plugins page's categories and search. A ported plugin keeps the tags it had. The allowed tags are Accessibility, Activity, Appearance, Chat, Commands, Console, Customisation, Developers, Emotes, Friends, Fun, Media, Notifications, Organisation, Privacy, Reactions, Roles, Servers, Shortcuts, Utility and Voice; a manifest with any other is refused.

`programs` is optional: the names of programs that are installed beside the library for something other than ProtonnCord to run, as DiscordMCP's `["protonncord-discord-mcp.exe"]` is by an AI tool. The host never runs them, and they get nothing of the plugin's sandbox or permissions: they are ordinary programs of the user's. `cargo xtask plugin <name>` also builds the crate in the plugin's `server` folder, if it has one.

### Declared settings

A manifest may also declare the plugin's settings page, so it is there, with its switches changeable, before the plugin has ever run:

```json
"settings": {
  "title": "Example Plugin",
  "description": "Shown under the title.",
  "items": [
    { "kind": "section", "title": "Options" },
    { "kind": "switch", "id": "loud", "title": "Be loud", "subtitle": "Optional.", "checked": true },
    { "kind": "button", "id": "check", "title": "Check now", "label": "Check" },
    { "kind": "choice", "id": "speed", "title": "Speed", "options": ["Slow", "Fast"], "chosen": 0 },
    { "kind": "input", "id": "name", "title": "Name", "value": "Default" },
    { "kind": "text", "title": "A line of words" }
  ]
}
```

The rows are the ones `set_items` takes, and `checked` is what a switch shows until the plugin has run: give it the plugin's default. A choice lists its `options` and the number of the `chosen` one, and a text field its `value`, or `"secret": true` for one whose text is never shown (see `set_items` below). `"under": true` folds a row away under the one above it, `"hint"` is what an empty field says is typed in it, `"search": true` makes a field a search bar, `"shape"` and `"menu"` make it one that is set by hand (see `set_items`), such as `"shape": "slider 0 100 1 %"`, and `"tag"` is a tag on a line of text or a switch. `description`, `items`, `subtitle` and `checked` are optional. At most 256 rows; IDs are 1 to 64 printable ASCII characters without spaces and unique on the page. Once the plugin has run, what it last published replaces the declared page, so declare the rows the plugin publishes in `start` and leave out what it only knows when running.

A switch changed on the declared page reaches the plugin as a switch event the first time it runs. ProtonnCord 0.3.0 and earlier refuse a manifest with a `settings` key, as they do any key they do not know.

ABI 1.9 provides `window`, `settings`, `features`, `tasks`, `storage`, `secrets`, `messaging`, `translation`, `quests`, `spotify`, `blocked_messages`, `net`, `desktop`, `devices`, since 1.8 `requests` and `send`, and since 1.9 `client`, `render`, `menus`, `theme`, `events`, `commands`, `header`, `expressions`, `profiles`, `navigation`, `presence`, `chat`, `channels`, `audio`, `account`, `sound`, `member_list`, `uploads`, `lists`, `overlay` and `shortcuts`.

## Host APIs

The core table (`pc_host_api_v1`) stays minimal:

- `log` writes a plugin-scoped line to `logs/latest.log` and is safe from any plugin thread.
- `data_dir` returns the plugin's namespaced persistent directory using the standard two-call buffer pattern. It is the one place on the PC the plugin can write.
- `get_interface` obtains a capability-gated, independently versioned extension table.

An interface whose place in Phoenix this build could not find is still handed out, as long as the manifest declares its capability and the host has the version asked for, so a Discord update that breaks one feature leaves the plugin running with the rest. Its functions then answer this way:

- Registrations (a page and its items, hooks, handlers, rules, commands, watchers) are checked as always, kept, and answer `PC_OK`. They do nothing until a build has the place. The few a plugin uses to tell its user a feature is gone still answer `PC_UNSUPPORTED`: client tweaks, `requests.set_flags`, notification rules, the message projector and the encryptor. Each says so where it is described.
- Actions and queries that need the place answer `PC_UNSUPPORTED`. So do calls that need Phoenix's signed-in session on a build whose send guard was not found, since no session ever comes; with the guard they answer `PC_INVALID_STATE` until Phoenix has signed in.
- `protoncord.features` reports the interface as `PC_FEATURE_UNAVAILABLE`, with the reason. A plugin that wants to know asks it.
- The host logs each feature a plugin runs without once, such as `ClearURLs: settings page is not available on this Discord build (...); the plugin runs without it`. The plugin's row on the **Plugins** page is tagged **Limited**, and its page lists what is missing.

`protoncord.window` is the exception: on a build without the window border its lookup returns `PC_UNSUPPORTED`. When a plugin's `init` or `start` fails, the log names the host call that refused it, such as `get_interface("protoncord.settings")`.

### `protoncord.window` v1 (`window`)

Sets or resets the Phoenix window border color (`set_border_color`, `reset_border_color`). In Rust: `host.window()?`.

### `protoncord.settings` v1 (`settings`)

A plugin's settings page and its composer button. The page needs the native Phoenix sidebar integration. On a build where it did not succeed the interface is still handed out (see [Host APIs](#host-apis)): the page and its items are kept but shown nowhere, while the composer button, which does not need the sidebar, shows wherever this build's composer was found. `protoncord.features` says why.

- `publish_page(title, description)` publishes the page. It is not listed in the sidebar: the plugin's tile on the **Plugins** page opens it, and shows a gear while the plugin is on and has something to set.
- `set_items(items, count)` replaces the rows below the description (at most 256; hosts before 0.4.26 took 64): text, buttons, switches, section headings, and since 1.9 text fields and choices (`pc_settings_item_v1`). A section heading (`PC_SETTINGS_ITEM_SECTION`, since 1.6) starts a group: its title and optional subtitle are shown above a card holding the rows up to the next heading. Rows before the first heading are grouped by the host, controls and information apart. Call it again whenever their state changes; the page redraws when they differ. A title is up to 200 bytes and a subtitle up to 4096: what is longer is cut, and a control character shows as a space, so another's words can be passed as they are. The host adds the plugin's own switch and its permissions to the page.
- A text field (`PC_SETTINGS_ITEM_INPUT`, since 1.9) shows `label` as its text, or nothing when `checked` is set: a secret, such as a key, is never shown or published back. Clicking it lets the user type one line of up to 4000 characters, with a caret, a selection, the clipboard and undo as in any text field (a secret is never copied out). A click puts the caret where it lands, Shift+click and a drag select, a double click takes the word under it and a third click all of it. Enter, Tab or a click elsewhere leaves it, Escape leaves it as it was, and when its text changed the handler gets its ID with value 0. `input_text(id, channel, sink)` then reads what was typed (`PC_NOT_FOUND` for an ID that is not a field on the page or menu). It is the only way the text reaches the plugin, so a secret field's text is read once and kept by the plugin, not the page.
- A choice (`PC_SETTINGS_ITEM_CHOICE`, since 1.9) shows 2 to 250 options (`PC_MAX_CHOICES`; the first 1.9 hosts took 16), the lines of `label` (each 1 to 60 characters), with the one numbered `checked` (from 0) chosen. Two or three short options are buttons beside the row's title; more are a dropdown, whose list opens over the page under it (over it, near the window's foot), lights the option under the mouse, is moved through with the arrow keys, Page Up and Down and Enter, closes on Escape or a click elsewhere, and from eight options has a search field that takes what is typed. Picking another sends its ID with the option's number. Publish the rows again with the new choice, as for a switch.
- A line of text or a switch may carry a tag: its `label`, up to 60 bytes, is shown at the row's end as a few words of how it stands, such as "Running". Earlier hosts leave it out.
- A row whose `kind` has `PC_SETTINGS_ITEM_UNDER` (0x100) OR'd in folds away under the last row before it that has not: that row's title opens and closes them, and they start closed. Use it for what is rarely changed about a thing in a list, such as its arguments, and to remove it. A heading cannot fold.
- A text field's `label` may have a second line: what an empty one says is typed in it, up to 200 bytes, in place of "Type here". With `PC_SETTINGS_ITEM_SEARCH` (0x200) OR'd into its kind it is Discord's search bar, whose text the handler is told of as it is typed. A field with neither a title nor a subtitle is as wide as the page. Hosts before 0.4.26 refuse a page with either flag (`PC_UNSUPPORTED`).
- A text field may be set by hand instead of typed in. To the plugin it is the same field: its text is a number, a colour or IDs, the handler gets its ID when it was set, and `input_text` reads it. A third line of `label` is its shape, and an earlier 1.9 host refuses a page with one (`PC_INVALID_ARGUMENT`); one this host does not know is `PC_UNSUPPORTED`.
  - `slider <low> <high> <step> [unit]`: a number, dragged. The unit, such as `%` or `px`, is shown after it.
  - `colour`: `#rrggbb`, with a swatch that opens Discord's colour picker. `colour optional` may also be empty.
  - `font`: the name of a font Windows has, from a dropdown, or nothing, which the dropdown calls what the empty field says.
  - `table <column>|<column>`: entries of one to four cells each, such as what to replace and what with. A row for each and an empty one after them, where typing adds another; what a column is called shows in its cells while they are empty. The text is the rows parted by U+001E (`ROW_END`), each its cells parted by U+001F (`CELL_END`), up to 32 KB; rows left empty may be among them.
  - Any of `people`, `blocked` (only those the account blocked or ignored), `chats`, `channels` and `servers`: IDs parted by commas. The host shows who and what they are by name, each with a press that takes it off, and a dropdown of the account's friends and DMs, its DMs and group DMs, the channels it knows or its servers to add from. The plugin learns no names from this and needs no permission for it. A fourth line of `label` names an item for the menu of a person, a channel or a server: it is ticked for one on the list, and a click puts it on or takes it off. Name what it does to that one, such as `Never Ping Me`.
- `<@id>` and `<#id>` in a row's title or subtitle are shown as that person's or conversation's name, or as the ID until the host knows it.
- `set_handler(handler, user)` receives events: a button's ID with value 0, a switch's ID with its new state, and `"composer"` with the conversation's channel ID when the plugin's composer button is clicked. Events run on a host worker thread, never Phoenix's UI thread, so the handler may block (for example on a hardware key); none are delivered once the plugin is draining.
- `set_composer(channel, state, tooltip)` shows the plugin's button in the message composer of `channel`, or of every conversation without a state of its own when `channel` is 0: `PC_COMPOSER_NEUTRAL`, `ACTIVE`, `WARNING` or `DANGER`, or `HIDDEN` to remove it. `PC_COMPOSER_DMS_ONLY` OR'd into a state keeps the button to DMs and group DMs: it is not shown in a server's channels, as for Secure Messaging's lock. It is new in 1.9: an earlier 1.9 host returns `PC_UNSUPPORTED`, so set the state again without it.
- Add `PC_COMPOSER_NOTIFY_CLOSE` to receive `composer:closed` with the channel ID and value 0 when a menu is dismissed, replaced or left behind on navigation. This event grants no clipboard or desktop access. On `PC_UNSUPPORTED`, retry without this flag.
- `set_composer_icon(icon)` (since 1.8) gives the plugin's composer buttons one of Phoenix's own icons by name, such as `Keyboard` or `EyeSlash`; an empty name restores the lock. `PC_NOT_FOUND` when this Phoenix has no icon of that name. The table ends before it on older hosts: check `struct_size` (the Rust SDK returns `UNSUPPORTED`). The state still sets the colour.
- `set_composer_menu(channel, title, subtitle, items, count)` sets what the button opens in `channel`: a dialog with the title and subtitle beside **Close**, then the rows, grouped as on the settings page. It is drawn in the middle of the window, which is dimmed behind it and does not take the mouse while it is open, except for the title bar. The button opens it; **Close** closes it, and so do a click outside it and leaving the conversation. A plugin that sets no menu hears of every click of its button. Its buttons and switches send their IDs with the channel. Rows that do not fit the window scroll under the title and **Close**; there is no scrollbar, so keep the rows that matter most first.

The handler and composer buttons are removed when the plugin unloads. The page is not: the host remembers the page and rows a plugin last published (in `data\.pages`), and shows them while the plugin is off, starting or being restarted, so what it sets can be set whether or not the plugin runs: switches, dropdowns and fields of every shape. Left out while it does not run are the rows only the plugin can answer for: buttons, lines of text, searches and secrets, and a heading with nothing else under it. What was changed then is delivered as an ordinary event once the plugin has published its rows and set its handler again, unless the plugin already publishes it that way. So publish the page and its rows in `start`, with each as the plugin has it saved, and handle their events as at any other time. A plugin that has never run shows the page its manifest declares (see [Declared settings](#declared-settings)), or none if it declares none. In Rust: `host.settings()?.publish_page(title, description)?`, `.set_items(&[SettingsItem::Section { .. }, SettingsItem::Button { .. }])?`, `unsafe { .set_handler(Some(on_event), user) }?` and `.set_composer(channel, COMPOSER_ACTIVE, "Encrypted")?`.

### `protoncord.features` v1 (`features`)

Reports which interfaces and Phoenix sites are available on this build, and why any unavailable or roadmap interfaces are not live (`list`, `get`). Each entry (`pc_feature_info_v1`) carries its kind (`PC_FEATURE_INTERFACE` or `PC_FEATURE_SITE`), state (`PC_FEATURE_AVAILABLE`, `PC_FEATURE_UNAVAILABLE`, or `PC_FEATURE_UNSUPPORTED`), highest live version, name, and reason string.

In Rust: `host.features()?.list()?` and `host.features()?.get("protoncord.storage")?`.

### `protoncord.tasks` v1 (`tasks`)

Runs callbacks on the host worker lane (`PC_LANE_WORKER`), schedules one-shot and repeating monotonic timers (`pc_timer_spec_v1`), and cancels operations (`cancel`). Repeating timers serialize their ticks and stop if cancelled or if the callback returns any status other than `PC_OK` (such as `PC_CANCELLED` or `PC_PLUGIN_PANICKED`). Optional `drop_user` callbacks run exactly once after all callback invocations finish and before unload drain completes. `PC_LANE_UI` and `PC_LANE_EVENTS` currently return `PC_UNSUPPORTED`.

In Rust: `host.tasks()?.spawn(...)`, `tasks.after(delay, ...)`, and `tasks.every(delay, interval, ...)` return an owner-scoped `TaskHandle` that cancels on drop (or call `detach()` to scope lifetime to the plugin instance instead).

### `protoncord.storage` v1 (`storage`)

Provides a per-plugin namespaced key-value store under `<data_dir>/storage/` with snapshot-isolated atomic transactions (`begin`, `get`, `put`, `delete_key`, `list_prefix`, `commit`, `abort`). Each namespace allows concurrent read transactions (`PC_TX_READ`) and a single active write transaction (`PC_TX_WRITE`; a second concurrent writer in the same or another Phoenix instance receives `PC_CONFLICT` via an OS-backed per-namespace lock file). Every transaction refreshes its snapshot from disk at `begin`. Commits enforce a namespace size limit, write a CRC32-checksummed temporary file created exclusively (`create_new`) beside the target, flush with `sync_all`, and atomically replace via `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`.

In Rust: `host.storage()?.begin_read("ns")?` and `storage.begin_write("ns")?` return an owner-scoped `Transaction` that aborts automatically on drop unless `commit()` is called.

### `protoncord.secrets` v1 (`secrets`)

Wraps and unwraps sensitive bytes using Windows DPAPI (`CryptProtectData` / `CryptUnprotectData` with `CRYPTPROTECT_UI_FORBIDDEN`) inside a versioned, HMAC-SHA256 authenticated envelope (`PCSE` v1) for the current Windows user, with length-prefixed entropy bound to both the calling plugin's ID and a caller-supplied `purpose` string. Unprotecting with the wrong plugin ID, wrong purpose, different Windows user, or any tampered, empty, truncated, or extended ciphertext (including legacy raw DPAPI blobs without the `PCSE` header; no automatic migration is performed) returns `PC_DENIED`. Plaintext buffers returned by Windows are zeroized before `LocalFree`, and temporary host buffers are zeroized on drop.

In Rust: `host.secrets()?.protect("purpose", bytes)?` returns `Vec<u8>`, and `secrets.unprotect("purpose", &sealed)?` returns `SecretBytes` (zeroized on drop with redacted `Debug`).

### `protoncord.messaging` v2 (`messaging`)

The native composer supplies the account, channel and text for each user-initiated encryption callback. The plugin returns ciphertext and Phoenix owns delivery. `set_protected` puts a conversation on the host's protected list: from then on only what a plugin sealed for that conversation can be sent there, even after the plugin unloads.

Account discovery (`account`), membership (`recipients`, `channel_info`), history (`fetch`) and programmatic posts (`post`, `post_file`) run on the session Phoenix signed in with, which the host recognises and never exposes. They return `INVALID_STATE` until Phoenix has made a signed-in request, or `UNSUPPORTED` on a build whose send guard, where the host recognises the session, was not found. `post` and `post_file` accept only Secure Messaging envelopes and only DMs and group DMs. Credential-free CDN downloads (`download_attachment`) validate the channel and attachment ID.

`recipients` answers from memory while nothing changed: Discord says when a conversation gains or loses a member, and its list is then asked for again, as it is after five minutes. `channel_info` always asks. `attachments(channel, message)` gives the attachments of a message whose row the projector was asked for, as Phoenix holds them and without a request: a JSON array of `{ "id", "filename", "size", "url" }`, or `NOT_FOUND` for a message that was not drawn, or long ago. Hosts before 0.4.31 do not have it (`UNSUPPORTED`).

Several accounts can be signed in, and two of them can be in one conversation. `account` is the one Phoenix's window shows, and a call about a conversation is made as that one if the window shows the conversation, or else as the account that last reached it. `recipients_as`, `channel_info_as` and `post_as` take the account first, for what only one of them can answer or send: Discord lists a conversation's members without the account that asks, and a key or an envelope is worth nothing posted by another account. They return `INVALID_STATE` for an account that is not signed in, and were appended to the table after `set_notification_preview`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on hosts without them).

One plugin at a time holds the encryptor. On a build whose send guard was not found, `set_encryptor` answers `UNSUPPORTED`: without it the host could not keep plain text out of protected conversations. It can also register:

- `set_file_sealer(seal)`: messages sent with files become one encrypted message. Passing `NULL` clears only the sealer; messages with files are then refused. It is also asked, with no files, for a message the encryptor returned 0 for: it can write the text as an encrypted file, as for a text too long for an envelope, or return 0 to refuse. Beside files it may do the same with one file more than it was given, last.
- `set_file_preparer(prepare, finish)`: has a message's files sealed as soon as the user has added them, so that the host can upload them while the message is written. `prepare` is a file sealer given an empty text, and writes a number of its own for the sealed files, not 0, where a sealer writes the envelope. It runs on a thread of the host's and may be asked again as files are added or removed. `finish` is given that number and the text when the message is sent with exactly those files, and writes its envelope. When it returns 0, or the message's files are others, the message goes to the file sealer whole. Only the plugin that holds the file sealer may have it. Hosts before 0.4.31 end the table before it (`UNSUPPORTED`).
- `set_editor(open, seal)`: `open` gives the editor of the account's own message its text, on Phoenix's UI thread; `seal` returns the envelope that replaces the message's. A plugin that does not hold the encryptor gets `UNSUPPORTED`. Without an editor, edits in protected conversations are refused.
- `set_edit_sealer(seal)`: for edits that change the files of their message. It is asked for an edit the editor's `seal` returned 0 for, with the account, the channel, the message and the new text, and answers as a file sealer does: the message then has exactly those files, or none, in place of its own. A text can so move to a file, or back into the envelope. Only the plugin that holds the editor may have it. Since 0.4.31.
- `set_forwarder(forward)`: when the user forwards a message into a protected conversation, the host fetches that message and calls `forward` with the account, the conversation and the message as Discord's JSON object, from whichever conversation the user forwarded it (a server channel too; a forward of a forward carries the copy in `message_snapshots`). It writes the envelope and then each encrypted file's name to the first sink and each encrypted file to the second, as a file sealer does, and returns 1; the host uploads the files and sends that as a new message in place of Discord's forward. It may call `download_attachment` for the message's files. Returning 0, or having no forwarder, refuses the forward. A plugin that does not hold the encryptor gets `UNSUPPORTED`. It was appended to the 1.9 table after `set_editor`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on hosts without it).

For display, `set_decryptor` runs on Phoenix's markdown path with envelope text alone. Its results and explicit `reveal` calls can apply to every copy of an envelope; a row Phoenix drew before its envelope was revealed is drawn again with the plaintext. Keep private text in `set_projector`, which runs in the background with the row's author, channel and message ID, for rows holding an envelope (`PCEM1:` to `PCEM3:`) or a key announcement (`PCEK1:`). Return JSON `{ text, attachments, replace_attachments, flags, row_only, quote, menu, tone, link_previews, account }` with `"row_only": true` to keep text on that row. A `row_only` row may add `"quote"`, the message's own text: it is shown where that very message (the same conversation, ID, author and envelope) is quoted, in a reply's header and by Copy Text, and nowhere else. Leave it out of rows that are no text of the message, such as a failure or a warning. A row that is not `row_only` is quoted as its `text`. This supports files and voice flags. Text is limited to 256 KiB. With `"link_previews": true` the host sends the links in `text` to Discord's link preview service (`/unfurler/embed-urls`) and shows the embeds it makes; set it only when the user turned previews on. The row is drawn at once and again when the previews arrive. The host ignores legacy `embed_urls`. Use `serve_media` for a local URL to each decrypted file. Calling `invalidate_projections` discards cached rows and file URLs; `reproject(channel, message)` projects one row again, and the row keeps what it shows until the new projection is ready.

A row is projected once for every account signed in. One that another account would see otherwise, such as whether a key is verified, names the account it is for in `"account"` (its ID, a string): when Phoenix shows another, the row keeps what it shows and is projected again.

Registering a projector returns `PC_UNSUPPORTED` when the host cannot display verified rows on this Discord build (the plugin's page then lists message rows as missing), and `PC_CONFLICT` when another plugin holds the projector. The markdown label may still work. Keep private content out of that label and report the display problem separately from key or sending status. Clearing the projector remains available with the usual permissions.

- `menu` is up to 4 items `{ "id", "label" }` added to the row's message menu: an ID of 1 to 64 printable ASCII characters and a one-line label of up to 64 characters. A click is sent to the plugin's UI handler (`settings`) as an event with the item's ID, the row's channel and the value 1, as a settings control's is. A projection with an item outside these is refused.
- `tone` sets the row apart: `"secure"`, `"warning"` or `"danger"` draws it in a box tinted the theme's `status-positive`, `status-warning` or `status-danger` at 7%, with a 2-pixel bar of that colour down its left side. Rows next to each other join into one band. Any other value refuses the projection.

A large encrypted file need not pass through the plugin. `open_sealed(channel, attachment, url, size, key, nonce, aad, prefix)` has the host download the attachment from Discord's CDN (in parallel ranges where the CDN allows) and open it with AES-256-GCM (a 32-byte key, a 12-byte nonce and up to 4096 bytes of associated data; the ciphertext is exactly `size` bytes, at most 500 MiB, with its tag at the end). The plaintext stays in the host under a handle; the plugin is given the ciphertext's SHA-256, the plaintext's length and its first `prefix` bytes (at most `PC_MAX_OPENED_PREFIX`, 1 MiB) to check before it shows anything. It returns `PC_CONFLICT` when the file was fetched but did not open under the key (it is not what was sealed, and fetching it again does not change that) and `PC_ERROR` when it could not be fetched. `serve_opened(handle, message, index, offset, name, mime)` then serves the plaintext from `offset` on, as `serve_media` would, and returns `{"url", "width", "height"}` (a picture's or video's size, read from the file, or `null`); `discard_opened(handle)` drops it. A handle is used once. Opened files wait at most 3 hours to be served, long enough for a small file to wait for a large one of the same message, 64 at a time and 1 GiB in all, the oldest dropped first, and all of a plugin's when it unloads. They are zeroized when dropped. These four were appended to the messaging table after `set_forwarder`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on hosts without them).

The registered projector can also call `set_notification_preview` to give the text of a desktop notification. Phoenix and plugins' notification rules decide first. For a notification they allow, of a message whose text is a PCEM envelope, the callback gets the displayed account, the channel, the message ID, the author and the envelope, and returns the text to show or `None`. Phoenix waits for it, so it uses only what it holds in memory. The host then shows a Windows notification titled with the author's name, as the message gives it, and the plugin's name. It plays no sound of its own: Phoenix plays the message's sound as it would have. Phoenix's own notification is shown instead when the callback returns nothing, when the plugin is past `events.notify`'s limit, or when Windows refuses. The Windows notification has none of Discord's buttons, can show on the lock screen and stays in Windows' notification history, so a plugin returns text only when the user has turned this on. The callback goes when the projector does. It was appended to the messaging table after `reproject`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on hosts without it).

New Rust clients require version 2 before using messaging. The C table retains its v1 layout.

| Function | Needs |
|---|---|
| `account` | `account: identity` |
| `recipients`, `channel_info`, `recipients_as`, `channel_info_as` | `account: conversations` |
| `fetch`, `attachments` | `messages: read` |
| `post`, `post_as` | `messages: send` |
| `post_file` | `messages: send`, `files` |
| `download_attachment` | `messages: read`, `files` |
| `set_protected`, `is_protected`, `set_encryptor` | `messages: rewrite` |
| `set_file_sealer`, `set_file_preparer` | `messages: rewrite`, `files` |
| `set_editor` | `messages: read`, `rewrite` |
| `set_forwarder`, `set_edit_sealer` | `messages: read`, `rewrite`, `files` |
| `set_decryptor`, `set_projector` | `messages: read`, `display` |
| `set_notification_preview` | `messages: read`, `display`, `account: identity`, `discord: notifications` |
| `reveal`, `invalidate_projections`, `reproject` | `messages: display` |
| `serve_media`, `serve_opened` | `messages: files`, `display` |
| `open_sealed` | `messages: read`, `files` |
| `discard_opened` | `messages: files` |

In Rust: `host.messaging()?`.

### `protoncord.translation` v1 (`translation`)

Registers a single generation-owned provider behind the native **Translate** message menu action. The handler receives an operation ID and borrowed UTF-8 text on the UI thread. It copies the text, queues work, and returns a status. `active` reports whether the request still belongs to the generation and signed-in account. `finish` consumes a pending request. An empty response clears the pending request after failure, and a non-empty response projects the matching message body locally until **Untranslate** or plugin unload. The host owns menu placement and retains the original text for matching message edits. Protected conversations are excluded.

Needs `messages: read_selected` to register the provider and `messages: display` to finish a translation.

In Rust, use `host.translation()?`.

### `protoncord.quests` v2 (`quests`)

Controls the visibility of the native Quest and Bounty bars through `hide_bar`. Each plugin generation contributes its own preference. The host removes it on unload.

Version 2 appends `account`, `request`, `configure`, `publish`, and `notify` after the version 1 prefix. C plugins using these callbacks should request minimum interface version 2 and verify that `struct_size >= sizeof(pc_quests_api_v1)`. Existing binaries requesting version 1 can continue to call `hide_bar`.

Needs: `account` `account: identity`; `request` `api: quests`; `hide_bar`, `configure` and `publish` `discord: interface`; `notify` `discord: notifications`.

In Rust, `host.quests()?` requests version 2 and validates the table before use.

Quest `request`s run as the signed-in account and are limited to the quest routes: `GET /quests/@me`, `/quests/@me/claimed`, `/quests/{id}` and `/users/@me/channels`; `POST /quests/{id}/enroll`, `video-progress`, `heartbeat` and `claim-reward`; and the OAuth and activity-proxy routes activity quests use. Like every request the host makes to Discord for a plugin, they are sent one at a time with a short pause between them, and a route Discord answered 429 gets a 429 of the host's own, without being sent, until the `retry_after` Discord gave is over (a wait of five seconds or less is sat through instead).

`publish(json)` takes `{"account": <user ID>, "tiles": [{"quest": "<quest ID>", "label": "Complete", "action": "complete:<quest ID>"}]}`: for each quest named, the primary button on its tile in Discord's Quest Home (Watch, Play, Accept Quest) shows `label` (1 to 32 characters) and, when clicked, sends `action` (1 to 64 printable ASCII bytes) to the plugin's settings handler instead of doing what Discord's would. A quest left out keeps Discord's button. A view that also has a `title`, `description`, `actions` or `cards` replaces Quest Home with a page of the plugin's. At most 100 tiles; a label is kept for the session, and at most 512 different ones are taken.

### `protoncord.spotify` v1 (`spotify`)

Adjusts Phoenix's Spotify integration. `configure(flags)` replaces the plugin's flags: `SPOTIFY_PREMIUM` (`PC_SPOTIFY_PREMIUM`) makes Phoenix store the linked account as Premium whenever it refreshes it, so Listen Along is offered, and follows each Listen Along play that Spotify accepts with a seek to the host's position, since Spotify starts the track at 0 for an account without Premium; `SPOTIFY_NO_AUTO_PAUSE` skips the routine that pauses Spotify, logs the event and shows the notice while you talk in voice. Flags from every plugin are combined and removed when a plugin unloads.

Needs `discord: connections`.

In Rust, `host.spotify()?.configure(SPOTIFY_PREMIUM | SPOTIFY_NO_AUTO_PAUSE)?`.

### `protoncord.blocked_messages` v1 (`blocked_messages`)

Filters blocked and ignored users' messages out of Phoenix's chat timeline and suppresses their unread indicators and notifications. A reply to a message the filter hides is drawn without its reply header, as an ordinary message, unless `BLOCKED_HIDE_REPLIES` hides the reply too. `configure(flags, override_users)` replaces the plugin's filter configuration (`BLOCKED_ACTIVE`, `BLOCKED_HIDE_IGNORED`, `BLOCKED_DISABLE_NOTIFICATIONS`, `BLOCKED_ALLOW_AUTOMOD`, `BLOCKED_HIDE_REPLIES`, `BLOCKED_DEFAULT_HIDE`, plus optional user ID overrides). Passing `flags == 0` or unloading the plugin restores stock Phoenix behavior live without a restart.

Needs `messages: hide`.

In Rust, `host.blocked_messages()?.configure(flags, &override_users)?`.

### `protoncord.net` v1 (`net`)

`request(request, &status, sink)` sends one HTTPS request (`pc_net_request_v1`: method, `https://host/path?query` URL, `Name: value\r\n` header lines, body, timeout, largest answer) and writes the answer's body to the sink once it has all arrived. The URL's host must be listed under `permissions.net`, or the call returns `PC_DENIED`. A `GET` or `HEAD` follows up to five redirects to `https://` hosts that are listed too, as a GitHub release's download goes on to GitHub's file host; the plugin's headers go only to the first host, but for `Range`, so a file larger than one answer holds can be fetched in parts. A redirect anywhere else, and any redirect of another method, comes back as it is, so a listed host cannot send a plugin somewhere unlisted. There is no cookie jar and no Windows sign-in: a request carries only the headers the plugin gives it. `Host`, `Content-Length`, `Transfer-Encoding`, `Connection`, `Upgrade`, `Expect`, `TE`, `Trailer` and the proxy headers are the host's to set and are refused, as are `CONNECT` and `TRACE`.

The timeout defaults to 30 seconds and is at most 120; the answer may be at most 1 MiB unless the request raises that, up to 64 MiB. `PC_TIMEOUT` when no answer came in time, `PC_BUFFER_TOO_SMALL` when the answer was larger than allowed, `PC_INVALID_STATE` when the plugin was stopped meanwhile (unloading a plugin ends its requests). The call blocks: make it from a task, never from a UI callback.

In Rust: `host.net()?.request(&Request { headers: &[("Authorization", key)], ..Request::post(url, body) })?` returns the HTTP status and the body.

### `protoncord.desktop` v1 (`desktop`)

What a sandboxed plugin can no longer do for itself, done by the host as far as `permissions.desktop` and `permissions.read` allow; anything else returns `PC_DENIED`.

- `clipboard_text(sink)` (`clipboard`) writes the clipboard's text, or returns `PC_NOT_FOUND` if it holds none. It works only within five seconds of the user clicking something of the plugin's: one of its settings buttons or switches, one of its menu items, a button of one of its windows, or the accept button of a line it asked for (`ask`). So a plugin cannot watch the clipboard.
- `set_clipboard_text(text)` (`clipboard`, since 1.9) puts text on the clipboard, at most `PC_MAX_CLIPBOARD_TEXT` (1 MiB). The same five seconds apply, so a plugin copies only when the user asked it to. It is at the end of the table: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on older hosts).
- `open_link(url)` (`links`) opens a web link in the user's browser: `http` or `https` with a host, at most `PC_MAX_LINK` (4096) bytes, no spaces, quotes or control characters; anything else is `PC_INVALID_ARGUMENT`. The same five seconds apply. It was appended to the 1.9 table after `set_clipboard_text`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on hosts without it).
- `edit_file(name)` (`edit`) opens a file from the plugin's own data folder in Windows' Notepad, by its name there. The same five seconds apply.
- `show(dialog, &outcome)` (`dialogs`) shows text with up to five buttons, or **Close** when it names none, over Phoenix's window and waits for it to close. It looks like one of Discord's own dialogs, and under its title the host says whose it is ("SendTimestamps plugin"). Text too long for the window scrolls; it can be selected, and Ctrl+C copies what is selected or else all of it. The cross in its corner, Escape and a click beside it close it, and it takes no answer in its first half second. Where it cannot be drawn (Phoenix is minimised or its window is too small) it is a window of Windows' own. It returns `PC_DIALOG_CLOSED`, `PC_DIALOG_INVALIDATED` or `PC_DIALOG_BUTTON + n`. With `PC_DIALOG_MARKDOWN` the body's bold, italic, strikethrough and code markdown is shown as formatting; nothing in the text can become a link or a control. An optional PNG or JPEG is shown under the text: at most 4 MiB, 4096 pixels a side and four million pixels, stripped to its picture data before it is decoded; `PC_UNSUPPORTED` if it cannot be shown. The optional `active` callback is asked about twice a second, on the thread that called `show`, whether the dialog is still wanted; 0 closes it.
- `ask(title, accept, active, user, sink)` (`dialogs`) asks for one line of text in a window like that of `show`, with **Cancel** and the button `accept` names, which Enter presses too; `PC_CANCELLED` if the user closed it instead.
- `save_file(name, bytes)` (`save`) opens Windows' Save dialog starting from the suggested name and writes the bytes, at most 192 MiB (`PC_INVALID_ARGUMENT` beyond), where the user chooses. The file keeps the suggested name's extension, is marked as coming from the internet, and cannot be something Windows runs (`.exe`, `.bat`, `.lnk`, `.js` and the like are `PC_INVALID_ARGUMENT`). `PC_CANCELLED` if the user chose nowhere.
- `read_file(path, max, sink)` reads a file listed under `permissions.read`, or in a folder listed there. The path may start with a `%VARIABLE%` that one of the plugin's own `read` entries starts with: the host fills it in from Phoenix's environment, so the plugin needs neither the variable nor the `environment` permission to read there. `PC_NOT_FOUND` when there is no such file or the variable is not set, `PC_BUFFER_TOO_SMALL` when it is larger than `max`. Paths that pass through a link or junction are refused.
- `run(request, &exit_code, output, errors)` (`permissions.run`, appended to the 1.9 table after `open_link`: check `struct_size`) runs a program listed under `permissions.run` and waits for it to end (`pc_run_request_v1`: the program's name, its arguments one a line, each ended by `\n`, what it reads on its standard input, a timeout and the most it may print). The host finds it on Phoenix's `PATH` by its name with `.exe`, `.com`, `.cmd` or `.bat`, in folders written out whole, or else as a copy the plugin installed itself: `programs\<name>\<name>.exe`, `programs\<name>\bin\<name>.exe` or, for a Python environment, `programs\<name>\Scripts\<name>.exe` in its data folder, or, where none of those is there, `<name>.cmd` or `<name>.bat` in the first two. A copy the plugin wrote from its sandbox carries Windows' low integrity label, which would start it at low integrity too, unable to use the desktop or the files beside it; the host writes it again as its own before starting it, so it runs as the user. `PATH` comes first, so a plugin's copy never stands in for a program the user has. It runs it as the user, outside the sandbox, with Phoenix's environment, in the plugin's data folder and without a window. Nothing passes through a shell: the arguments reach the program as they are, at most 64 of them and `PC_MAX_RUN_ARGUMENTS` (16 KiB) together, with no control characters, and a batch file is refused any argument holding `"`, `%`, `!`, `^`, `&`, `|`, `<`, `>`, `(` or `)`. So put what the program should work on in its input, not its arguments. The request's `environment` sets variables for the run over Phoenix's own, `NAME=value` one a line, each ended by `\n`: at most 32 of them and `PC_MAX_RUN_ENVIRONMENT` (4 KiB) together, no control characters, and, for a batch file, none of the characters above in a value. Only the program's own settings may be set, as its arguments set them: a name is capitals, digits and `_`, and starts with the program's name in capitals (what is not a letter or digit as `_`) and a `_`, as `GROK_HOME` does for `grok`; `PATH` and every other name is `PC_INVALID_ARGUMENT`. The field was appended to the request (`PC_RUN_REQUEST_FIRST_SIZE`, 64 bytes, without it): a host reads it when `struct_size` covers it, and ProtonnCord 0.4.17 and earlier run the program without the variables. The request's `output_file` names a file in the plugin's data folder, a name alone with no folder, that gets what the program prints as it prints it, so a task can read how the run is going while it waits, such as an agent's steps. It is made empty when the run starts, gets no more than the run may print, and stays when the run ends, for the plugin to delete. A name with a folder in it is `PC_INVALID_ARGUMENT`. It was appended to the request (`PC_RUN_REQUEST_SECOND_SIZE`, 80 bytes, without it): a host from before it writes no file. The timeout defaults to 60 seconds and is at most `PC_MAX_RUN_TIMEOUT_MS` (30 minutes; earlier hosts allow 5 and refuse more with `PC_INVALID_ARGUMENT`); what it prints may be 1 MiB unless the request raises that, up to 64 MiB. It writes the exit code, what the program printed to `output`, and the first `PC_MAX_RUN_ERRORS` (64 KiB) of its error output to `errors`, which may be `NULL`. `PC_NOT_FOUND` when no such program is installed, `PC_TIMEOUT` when it ran past its time and `PC_BUFFER_TOO_SMALL` when it printed more than allowed (it is ended either way), `PC_INVALID_STATE` when the plugin was stopped meanwhile. Each run is in a Windows job of its own, so ending it ends what it started, and unloading a plugin ends its runs. The host logs the program's name, exit code and time, never what it was given or printed. It blocks: call it from a task.
- `start(request, &handle)`, `write(handle, bytes)`, `read(handle, timeout_ms, sink)` and `end(handle)` (`permissions.run`, appended after `run`: check `struct_size`) run a program as `run` does and leave it running, for a plugin that talks to it over its standard input and output, as an editor talks to a language server. `start` finds and starts it as `run` would, writes the request's input to it (its timeout, most output and output file are not used) and writes its handle; a plugin may have `PC_MAX_PROCESSES` (4) running, and `PC_CONFLICT` beyond. `write` gives it at most `PC_MAX_PROCESS_WRITE` (4 MiB) on its standard input. `read` writes what it printed since the last read, at most `PC_MAX_PROCESS_READ` (4 MiB), waiting up to `timeout_ms` (at most `PC_MAX_PROCESS_WAIT_MS`, a minute) for something: `PC_TIMEOUT` when nothing came, `PC_NOT_FOUND` once it ended and all it printed was read. Its error output is not kept. `end` ends it and what it started; unloading the plugin ends them all, and so does a program that prints 64 MiB nobody reads. Every handle is the plugin's own: another plugin's is `PC_NOT_FOUND`. `read` blocks: call it from a thread of the plugin's.
- `ask_permission(entries, reason)` and `give_back(entries)` (appended after `end`: check `struct_size`; a host from before them is `PC_UNSUPPORTED`) let a plugin ask, while it runs, for programs and hosts its manifest could not name, as one that installs what the user picks: a language server, a tool. `entries` are one a line, each ended by `\n`, at most `PC_MAX_ASKED` (8), each `run:<program>` or `net:<host>` as the manifest would list them (no other kind can be asked for later); `reason` is at most `PC_MAX_ASK_REASON` (200 bytes) and is shown as the plugin's words. Entries the plugin already holds are left out, and `PC_OK` comes back at once when none are left. Otherwise the user must have clicked something of the plugin's in the last few seconds (a settings row, a menu item, a button it draws), or it is `PC_DENIED` without asking: a plugin cannot ask out of nowhere. The host then asks in a dialog of its own over Phoenix's window, with the plugin's name, each entry and the reason, and **Allow** or **Don't allow**: `PC_OK` when allowed, `PC_DENIED` when not or when it closes. The plugin's surfaces are hidden while it shows, and it takes no answer in its first half second. What is allowed takes effect at once, without a restart, is kept with the plugin's other permissions, and shows on its Permissions page, where the user can switch it off like any other. It needs the capability that carries it (`desktop` for `run`, `net` for `net`) and still goes through the same checks: a `run` entry is a program's name and a `net` entry a host. `give_back` drops entries the plugin asked for this way and no longer needs, as when what it installed is removed; it never touches its manifest's own. Both block: call them from a thread of the plugin's, `ask_permission` straight after the click.
- `protect(data, entropy, sink)` and `unprotect(data, entropy, sink)` (`protected`, since 1.7) have Windows encrypt bytes for the user's account on this PC, and decrypt what it encrypted for that account: `CryptProtectData` and `CryptUnprotectData` without any window, with `entropy` mixed in when it is not empty. `unprotect` opens what any program sealed for the account, which is what the permission says; `PC_ERROR` when Windows will not. For a plugin's own secrets `protoncord.secrets` needs no permission and binds them to the plugin.

Every window says whose it is: the host adds the plugin's name to the title. A plugin can have two open at once (`PC_CONFLICT` beyond that), and they close when it unloads. `show`, `ask` and `save_file` block until the user answers: call them from a task.

In Rust: `host.desktop()?`, then `.clipboard_text()?`, `.set_clipboard_text(text)?`, `.open_link(url)?`, `.edit_file("settings.json")?`, `.show(&Dialog { .. })?`, `.ask(title, accept, None)?`, `.save_file(name, &bytes)?`, `.read_file(path, max)?`, `.protect(&bytes, entropy)?`, `.unprotect(&sealed, entropy)?` and `.run(&Run { input, ..Run::new("claude", &["-p"]) })?`, which returns a `Ran` with `exit_code`, `output` and `errors`, and `.start(&Run::new("clangd", &[]))?`, which returns a `Process` to `write(bytes)`, `read(wait)` and `end()` (dropping it ends it too), `.ask_permission(&["run:node"], "To start the server you picked")?` and `.give_back(&["run:node"])?`; `Run`'s `environment` takes the variables as pairs, `&[("GROK_HOME", folder)]`, and its `output_file` the name of the file that gets the output as it comes.

### `protoncord.devices` v1 (`devices`)

- `security_key(request, result)` asks a security key or Windows Hello for a WebAuthn assertion (`pc_security_key_request_v1`) and waits for the user. The relying party must be listed under `permissions.security_key`. The plugin supplies the client data JSON, the one credential allowed to answer, and either an hmac-secret (PRF) salt or a request for the credential's large blob; it receives the authenticator data, the signature, the credential ID and that secret. Windows shows its own prompt, so the user always sees what is being asked. `PC_UNSUPPORTED` when this Windows cannot do what was asked, `PC_CANCELLED` when the user declined, `PC_NOT_FOUND` when the key had no secret of the kind asked for. Verify the signature yourself: the host only carries it.
- `usb_open(device, &handle, &os_error)` opens a WinUSB function by vendor, product, device interface GUID and interface number; the vendor and product must be listed under `permissions.usb`. `usb_describe` reports its class and endpoints; `usb_write` and `usb_read` transfer on an endpoint with a timeout of at most two minutes; `usb_reset` clears a stalled endpoint; `usb_close` closes it. Every function also stores Windows' own error code. `PC_NOT_FOUND` when no such device is plugged in, `PC_CONFLICT` when another program has it or the plugin already has eight devices open. Devices close when the plugin unloads.

In Rust: `host.devices()?.security_key(&SecurityKeyRequest { .. })?` and `host.devices()?.usb(&UsbDevice { .. })?`, whose `Usb` closes on drop.

### `protoncord.menus` v1 (`menus`, since 1.9)

Adds items to Phoenix's menus, and tells the plugin which was clicked on what.

- `set_items(items, count)` replaces the plugin's items, at most `PC_MAX_MENU_ITEMS` (32); none removes them. An item (`pc_menu_item_v1`) names the kind of menu (`PC_MENU_*`), an ID of 1 to 64 printable ASCII characters that comes back on a click, a label of 1 to 64 characters, and an icon. Items go after Phoenix's own, below a line, in the order plugins set them. A menu shows the everyday items and keeps the rest, plugins' items among them, in a submenu at its end (**More**, or **Message** when a link or selected text was clicked).
- `PC_MENU_ITEM_NEEDS_TEXT` shows the item only on messages that have text.
- `PC_MENU_ITEM_NEEDS_STICKER` (2) shows it only on messages that have a sticker.
- `PC_MENU_ITEM_NEEDS_ATTACHMENT` (4) shows it only on messages that have an attachment, and never in a conversation Secure Messaging protects.
- `PC_MENU_ITEM_NEEDS_MANAGE` (8) shows it only on messages the signed-in user may manage: their own, and others' in a server they own or where their roles give Administrator or Manage Messages. A channel's own permission overrides are not read, so Discord may still refuse in a channel that takes the permission away.
- `PC_MENU_ITEM_NEEDS_EMBEDS` (16) shows it only on messages that show embeds: they have some and `SUPPRESS_EMBEDS` is not set.
- `PC_MENU_ITEM_NEEDS_SUPPRESSED_EMBEDS` (32) shows it only on messages with `SUPPRESS_EMBEDS` set.
- An item with several `NEEDS_` flags shows only where all of them are met. For an item shown where either of two is met, list it twice, under two IDs and the same label: it shows once. All but `NEEDS_TEXT` are new: a 1.9 host without them returns `PC_INVALID_ARGUMENT`, so set the items again without the flag.
- The icon is one of Phoenix's own, as on its items: `PC_MENU_ICON_COPY` (Copy Text), `_LINK` (Copy Message Link), `_ID` (Copy Message ID), `_SEARCH` (Search with Google), `_OPEN` (an arrow out of a box, as on opening a link outside Phoenix) and `_DETAILS` (an i in a circle). `PC_MENU_ICON_NONE` leaves the label where an icon would be. An icon this host does not know shows none.
- `set_handler(handler, user)` sets the function told about clicks: the kind of menu, the item's ID and a JSON object for what the menu was opened on. It runs on a host worker thread, so it may block, show a window or copy. A click starts the five seconds in which the plugin may use the clipboard.

This Phoenix build has a place for these kinds of menu:

| Kind | The menu of | The object |
|---|---|---|
| `PC_MENU_MESSAGE` | a message | `{"message": {"id", "channel_id"}}` |
| `PC_MENU_USER` | a user: their name, avatar or row in the DM list | `{"user": {"id"}}` |
| `PC_MENU_CHANNEL` | a channel or category in a server's list | `{"channel": {"id"}}` |
| `PC_MENU_GUILD` | a server: its icon, or its name above its channels | `{"guild": {"id"}}` |
| `PC_MENU_MEDIA` | a message, opened on an image in it | the message's, with `"media": {"url", "content_type", "attachment_id"}` |
| `PC_MENU_LINK` | a message, opened on a link in it | the message's, with `"link": {"url"}` |
| `PC_MENU_EMOJI` | a message, opened on a server emoji in it | the message's, with `"emoji": {"id", "name", "animated"}` |
| `PC_MENU_ROLE` | a server role: its name in a profile's roles | `{"role": {"id", "guild_id"}}` |

Image, link and emoji items go in the message's menu, at its top beside Phoenix's own items for what was clicked, and only when the menu was opened on one. `content_type` and `attachment_id` are `null` for an embed's image. A file that is not an image gives no image items. `PC_MENU_LINK` (7) is new: a 1.9 host without it returns `PC_INVALID_ARGUMENT` for it.

Emoji items go in the message's menu the same way, only when it was opened on a server emoji. Phoenix's menu knows only the emoji's ID and whether it is animated; `name` is read from the message's text (`<:name:id>`) and is `null` when the text does not write it. A standard emoji and a sticker give no emoji items. Hosts before this one return `PC_UNSUPPORTED` for `PC_MENU_EMOJI`.

`PC_MENU_ROLE` (8) is new too: hosts before it return `PC_INVALID_ARGUMENT` for it. Phoenix's own menu of a role in a profile has only Copy Role ID; the role mention menu also has Open in Server Settings when you can manage roles. `guild_id` is `null` when Phoenix has not loaded the role: a profile's role is clicked without its server, which the host looks up. With `messages: read_selected` a role's object also has `name` and `color` (`#rrggbb`, `null` for none). Both are `null` when Phoenix has not loaded the role.

IDs are strings. Items of a kind whose place this build could not find are kept and `set_items` answers `PC_OK`, but they show nowhere, and the plugin's page lists that menu as missing. **ProtonnCord → Diagnostics** shows which menus were found. The `NEEDS_` flags are for a message's items only; on another kind they are `PC_INVALID_ARGUMENT`.

With `messages: read_selected` a message's object also has `author` (`id`, `username`, `global_name`), `content`, `timestamp` (ISO 8601), `type`, `flags`, `stickers` and `attachments`, and the image, link or emoji is given. A sticker is `{"id", "name"}`. An attachment is `{"id", "filename", "url", "content_type", "size"}`; `content_type` is `null` when Discord gave none, and at most 10 are listed. Without the permission there is no `media`, `link`, `emoji`, `stickers` or `attachments`. Conversations Secure Messaging protects never give their `content`, attachments, image, link or emoji.

To fetch an attachment, pass its `id` and `url` to `messaging.download_attachment` (needs `messages: read` and `files`).

Items and the handler end when the plugin unloads. Needs `discord: interface`.

In Rust: `host.menus()?.set_items(&[MenuItem { menu: MENU_MESSAGE, id, label, flags: 0, icon: MENU_ICON_COPY }])?` and `.set_handler(|click| ...)?` with `MenuClick { menu, item, target }`. `protonncord-plugin-kit` has `clicked_message(target)`, `clicked_id(target, kind)`, `clicked_media(target)`, `clicked_link(target)`, `clicked_attachments(target)`, `clicked_emoji(target)` (with `markdown()` and `image_url()`), `clicked_role(target)` (a `ClickedRole`, whose `mention()` is `<@&id>`), `id_field` and `snowflake_millis` for reading the object. Its `zip` module makes an uncompressed ZIP archive (`stored`, or an `Archive` that files are added to one at a time) and lists the files in one (`list`). `fetch::in_order` downloads many files, a few side by side.

### `protoncord.send` v1 (`send`, since 1.8)

Changes what the user sends or edits before it leaves.

`set_hook(hook, user)` sets, or with `NULL` removes, the plugin's send hook. It is called with each message the user sends or edits: the account, the channel, the edited message's ID (0 for a new message) and the JSON object Phoenix is about to send (`content`, `flags`, `allowed_mentions`, `message_reference`, `tts` and the rest). It returns `PC_SEND_PASS`, or `PC_SEND_REPLACE` having written the JSON object to send instead, at most `PC_MAX_SEND_BODY` (256 KiB). The host keeps `nonce` and `enforce_nonce` as Phoenix set them, so the message on screen still matches Discord's answer. Hooks from several plugins run in the order they were set, each given what the one before it answered.

Phoenix waits for the hook to send, so it must be quick: a plugin that keeps it waiting more than three seconds is ended, and the message leaves as it was. All of Discord's own work waits with it (events, other requests), since Phoenix does that on the one thread that builds the request.

`set_ahead(1)` is for a hook that cannot be quick because it asks the network, as a translator does. The host then calls the hook once more for each new message, **ahead** of the send: before Phoenix starts on the request, on a thread nothing waits for, with the same account and channel, message 0 and a body that holds only the message's text, `{"content": "..."}`. What the hook answers to that call is dropped. A hook that remembers what it worked out for a text answers the call that counts, a moment later, from memory. The host holds the message back for up to eight seconds meanwhile; Discord goes on working. The call ahead is not made for edits, for messages with files, or where the host cannot tell a message's text before its request starts (the hook is then only called as before, so it must still do the work there when it remembers nothing). A hook with effects beyond its answer, such as one that sends further messages, should not ask for it. `set_ahead(0)` stops it, as does removing the hook. It was appended to the 1.9 table after `insert_text`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on hosts without it). Conversations Secure Messaging protects are not given to hooks, and neither are messages sent with files. The hook ends when the plugin unloads. Needs `messages: rewrite`.

`insert_text(channel, text)` (since 1.9) types one line of text into the message box of `channel`, at its cursor, as the keyboard would, at most `PC_MAX_INSERT_TEXT` (4000 bytes) with no control characters (`PC_INVALID_ARGUMENT` otherwise). Like the clipboard, it works only within five seconds of the user clicking something of the plugin's, such as its composer button, a button of its window or the accept button of its `ask` (`PC_DENIED` otherwise). Phoenix must be showing that conversation (`PC_NOT_FOUND`). The message box gets the keyboard focus first, even when the click left it on the button; if the user is typing in another text field, such as the search box, the text goes there. It blocks for up to about a second and a half, so call it from the handler or a task. `PC_UNSUPPORTED` when this Phoenix cannot type, `PC_INVALID_STATE` when called on Phoenix's own thread. It is at the end of the table: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on older hosts). Also needs `messages: rewrite`.

In Rust: `host.send_hooks()?.set(|outgoing| ...)` with `Outgoing { account, channel, message, body }`, returning `Option<String>`, `.ask_ahead(true)` and `.insert_text(channel, text)?`. The `protonncord-plugin-kit` crate in `native/plugins/kit` has `edit_content` and `edit_body` for changing the JSON.

### `protoncord.requests` v1 (`requests`, since 1.8)

Changes what Phoenix sends to Discord's API before it leaves.

- `set_rules(rules, count)` replaces the plugin's rules (at most 64). A rule (`pc_request_rule_v1`) is a route and an action. The route is a path on Discord's API without the `/api/v9` prefix, such as `/science` or `/channels/*/typing`: a segment that is a lone asterisk matches any one segment, and the query is ignored. `PC_REQUEST_EMPTY` sends the request with every list in its JSON body emptied, so Discord still gets a well-formed request with nothing in it. `PC_REQUEST_STOP` keeps the request from reaching Discord: it goes to a route that does not exist and fails there. When rules from several plugins match, stopping wins. An empty list removes the plugin's rules.
- `set_flags(flags)` switches on changes that are not about one route. `PC_REQUESTS_NO_METRICS` stops Phoenix recording performance metrics, so its reports to `/metrics/v2` stop. `PC_UNSUPPORTED` when this Phoenix build has no place to make the change: **ProtonnCord → Diagnostics** says why, and the plugin's page lists it as missing.

Rules and flags end when the plugin unloads. Needs `discord: requests`.

In Rust: `host.requests()?.set_rules(&[("/science", REQUEST_EMPTY)])?` and `.set_flags(REQUESTS_NO_METRICS)?`.

### `protoncord.client` v1 (`client`, since 1.9)

Small changes to Discord's client, each with a name. A tweak does nothing until a plugin asks for it, and stops when the last plugin that asked turns it off or unloads.

- `set(tweak, value)` turns the tweak on for the plugin, or changes its value: at most `PC_MAX_TWEAK_VALUE` (256) bytes, and `""` for a tweak that takes none. When several plugins ask for the same tweak, the latest value is used.
- `clear(tweak)` turns it off for the plugin.

`PC_NOT_FOUND` for a name the host does not know, `PC_UNSUPPORTED` when this Phoenix build has no place to make the change (**ProtonnCord → Diagnostics** says why, `protoncord.features` reports each tweak as the site `client.<name>`, and the plugin's page lists it as missing), `PC_DENIED` without the tweak's permission, `PC_INVALID_ARGUMENT` for a value it does not take.

| Tweak | Value | Needs | What it does |
|---|---|---|---|
| `no-f1` | none | `discord: interface` | F1 does not open the help centre. Ctrl+Shift+H still does. |
| `title` | text | `discord: interface` | The window title says the text where it says "Discord": `#general \| Server - Text`. |
| `no-system-badge` | none | `discord: notifications` | No unread badge on the taskbar button. Turned off, the badge comes back with Discord's next change to it. |
| `custom-idle` | minutes | `discord: interface` | Discord shows the account as idle after this many minutes without input, from 10 (Discord's own) to 1440, or never for `0`. |
| `disable-call-idle` | none | `discord: interface` | A DM call is not ended after a few minutes alone in it. |
| `multi-voice` | none | `discord: interface` | Each signed-in account can be in a voice call at once: joining a call on one account no longer hangs up another account's. Calls going on are left as they are when it is turned off. |
| `no-rpc` | none | `discord: interface` | Other programs cannot reach Discord's local RPC: connections to its port are closed at once and its `discord-ipc` pipe takes no new clients. |
| `platform` | `web`, `android`, `ios`, `xbox`, `playstation` or `vr` | `discord: requests` | Discord tells its servers it is that platform, from its next connection, so others see the account there. |
| `always-trust` | none | `discord: interface` | Links to websites and applications open without the "Leaving Discord" dialog. The list of trusted sites is not changed. |
| `no-middle-click-open` | none | `discord: interface` | Middle-clicking a link or an image does not open it in the browser. A left click still does. |
| `open-in-app` | apps, comma-separated: `spotify`, `steam`, `epic`, `tidal`, `itunes`, `vrcx`, `telegram` | `discord: interface` | Links Discord opens for those apps open in the app instead of the browser: Spotify pages of tracks, albums, artists, playlists, shows and episodes (`spotify://`), Steam store, community and help pages (`steam://openurl/`), Epic store pages, TIDAL tracks, albums, artists, playlists, videos and mixes, Apple Music albums, artists, playlists and songs (`itunes://`), VRChat worlds and users through VRCX, and Telegram `t.me` names (`tg:`). Other links open as before. Short links such as `spotify.link` are not followed. |
| `notification-volume` | `0` to `100` | `discord: notifications` | Notification sounds, and their preview in Discord's settings, play at that percentage of their volume. Ringing and voice sounds are left. |
| `no-pending-count` | `friends`, `requests`, or `friends,requests` | `discord: interface` | The DM list shows no count beside Friends (incoming friend requests) or Message Requests, as the value names. The Home button and the Pending tab still count them. |
| `image-quality` | `full` or `original` | `discord: interface` | Images in messages, attachments and embedded images alike, are asked of Discord's media proxy at their own size instead of the size chat draws them: whole up to 2000 by 1200 pixels' worth, scaled down to that beyond. With `original` an attachment loads as the file itself from `cdn.discordapp.com`; an animated GIF then always plays. Images whose size Discord did not give are left. |
| `youtube-adblock` | none | `discord: interface` | YouTube embeds play without ads. The host adds a script of its own to each player's view; in YouTube's documents it takes the ads out of the player's data, hides what is left of an ad and skips one that plays anyway. A player started before the tweak keeps its ads. |
| `no-masked-paste` | none | `discord: interface` | Pasting a link over selected text in the message box pastes the link as it is, in place of the selection, not a masked link `[text](link)`. |
| `long-messages` | none | `messages: rewrite` | A message over Discord's length limit is not stopped in the message box: it goes on to the send hooks, so a plugin can split or shorten it. Unchanged, Discord refuses it and Phoenix shows it as failed. |
| `experiments` | none | `discord: interface` | User Settings lists the staff-only pages, Experiments, Build Overrides and Developer Options, under Staff Only. The account is not made staff, and experiment overrides set there change this client only. |
| `expand-roles` | none | `discord: interface` | A profile lists all of a member's roles at once, without the View All Roles pill. |
| `show-all-message-buttons` | none | `discord: interface` | A message's hover bar shows the buttons it shows while Shift is held (Copy Message ID, Copy Link, Mark Unread, Pin and the others the message allows) without Shift. |
| `more-quick-reactions` | a count from 1 to 20 | `discord: interface` | A message's hover bar offers up to that many quick reactions instead of three: your frequently used reactions, then Discord's defaults while there are fewer than three. |

In Rust: `host.client()?.on(TWEAK_NO_F1)?`, `.set(TWEAK_TITLE, "Mine")?` and `.clear(TWEAK_TITLE)?`.
### `protoncord.commands` v1 (`commands`, since 1.9)

Slash commands of the plugin's own, listed in Phoenix's slash-command list beside the built-in ones (`/shrug`, `/tableflip` and the rest) and run in the plugin when the user sends them.

`set(commands, count, run, user)` replaces the plugin's commands, at most 25. A command (`pc_command_v1`) has:

- a name: 1 to 32 of `a`-`z`, `0`-`9`, `-` and `_`, without the `/`;
- a description: 1 to 100 characters on one line;
- up to 25 options (`pc_command_option_v1`), each with a name and description like the command's, a type (`PC_COMMAND_OPTION_STRING` or `PC_COMMAND_OPTION_INTEGER`) and whether it is required. Required options come first.

A count of 0 or a `NULL` `run` removes the commands. `PC_CONFLICT` when a built-in command or another plugin's has one of the names. On a build with no place for them the commands are checked and answer `PC_OK`, but show nowhere and are not compared with others' names (**ProtonnCord → Diagnostics** says why).

When the user sends one, `run` gets the conversation's ID, the command's name, and the options the user gave as a JSON object by name: text as strings, whole numbers as numbers. It returns one of:

- `PC_COMMAND_SEND`, having written text to `reply`: Phoenix sends it as the user, as it sends `/shrug`. Needs `messages: send`; without it the text is shown as a notice.
- `PC_COMMAND_NOTICE`, having written text: shown to the user alone, in a window titled with the command and the plugin's name. Nothing is sent.
- `PC_COMMAND_NOTHING`: nothing is sent.

Either way the message box is cleared, as for a command that was sent. Phoenix lists the commands as **Built-In**, as it does its own.

The text is at most `PC_MAX_COMMAND_REPLY` (4000 bytes). Phoenix waits for `run`, so it must be quick: a plugin that keeps it waiting more than three seconds is ended. Commands end when the plugin unloads. Needs `discord: interface`.

In Rust: `host.commands()?.set(&[Command { name, description, options: &[CommandOption::text(..)] }], |invocation| CommandReply::Send(..))`, where `invocation.text("name")` and `.integer("name")` read the options.

### `protoncord.actions` v1 (`actions`, since 1.9)

Things a plugin does, or looks up, as the signed-in account through Discord's API. The host makes each request with the session it borrows from Phoenix; the plugin never sees the account's token. With more than one account signed in, a request about a conversation is made as the account that reaches it, and any other as the account Phoenix shows. Each call waits for Discord's answer, so make it from a task, a menu click or a timer, never from a command's `run` or a send hook without a time limit.

| Function | Needs | Does |
|---|---|---|
| `post(channel, text, reply_to, flags, &message)` | `messages: send` | Posts `text` (1 to `PC_MAX_POST_TEXT`, 4000 bytes) in the conversation, as a reply to `reply_to` unless it is 0, and writes the new message's ID. `PC_POST_NO_PINGS` pings no one, the replied-to author included. `PC_DENIED` in a conversation Secure Messaging protects: the text would leave unencrypted. |
| `pin(channel, message, action, &pinned)` | `messages: manage` | `PC_PIN_ADD`, `PC_PIN_REMOVE` or `PC_PIN_TOGGLE`, then whether the message is pinned now. Phoenix asks first when you pin from its own menu; this does not. |
| `members(channel, sink)` | `account: conversations` | The people in the conversation other than the account, as a JSON array of `{"id", "name", "bot", "roles"}`. A DM or group DM gives its recipients. A server channel, or the server's own ID, gives the members Discord has sent Phoenix for that server: its member list for the channels you open, people who wrote or typed, and members Phoenix asked for. Members in Phoenix's own member store are added, such as the authors of messages it loaded, with the roles it has for them; `name` is `""` for one the host has not seen named. A large server is never complete. `roles` lists a member's role IDs; it is empty in a DM. Hosts before it was added leave it out. |
| `friend_invites(action, code, sink)` | `account: friends` | `PC_FRIEND_INVITES_LIST`, `_CREATE` or `_REVOKE` (all of them with `code` empty, else that one), then Discord's answer as JSON. |
| `now_playing(sink)` | `account: activity` | The track Spotify is playing on the account Discord has linked, as JSON: `name`, `url`, `album` and `artists` (each with `name` and `url`), and `playing`. `PC_NOT_FOUND` when nothing is; `PC_INVALID_STATE` when no Spotify account is linked. |

| `request(method, path, body, &http_status, sink)` | `api: any` | A request of the plugin's own to Discord's API as the user. `method` is `GET`, `POST`, `PUT`, `PATCH` or `DELETE`. `path` starts after the API's version, as `/channels/{id}/messages?limit=50`, at most `PC_MAX_API_PATH` (2048) bytes. `body` is a JSON object or array, at most `PC_MAX_API_BODY` (1 MiB), or empty. It writes Discord's HTTP status and its answer and returns `PC_OK` whatever the status: 403 and 404 are answers. |

All return `PC_INVALID_STATE` before Phoenix has signed in (`PC_UNSUPPORTED` on a build whose send guard was not found, where no session ever comes) and `PC_ERROR` when Discord or Spotify refused; the host logs why, without what the request carried.

`request` was appended to the table after `now_playing`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on hosts without it). It is the one function here that is not a single action, so what it will not do is fixed by the host rather than by its name:

- A request whose path names signing in or the account's security (`auth`, `mfa`, `remote-auth`, `phone`, `email`, `devices`, `delete`, `disable`, `harvest`, `reset`), other programs' access to the account (`oauth2`, `connections`, `authorize`), money (`billing`, `payments`, `purchase`, `store`, `gifts`, `entitlements`, `premium`, and the like) or usage reports (`science`, `track`, `metrics`) is `PC_DENIED`, as is a body that sets `password`, `new_password` or `email`. The words are matched against each part of the path after percent-decoding, whatever their case.
- A request with a body to a conversation Secure Messaging protects is `PC_DENIED`: what it wrote would leave unencrypted. Reading one gives what Discord stores, the envelopes.
- The account's token is never in the answer: the host writes `[removed]` over it should Discord send it back.
- A path with `..`, an empty part, an encoded slash or anything but printable ASCII is `PC_INVALID_ARGUMENT`.

Discord's rate limits apply to the account as they do to Phoenix. The host waits once for a limit of up to five seconds and otherwise hands the 429 to the plugin.

In Rust: `host.actions()?` with `post(channel, text, reply_to, flags)`, `pin(channel, message, action)`, `members(channel)`, `friend_invites(action, code)`, `now_playing()` and `request(method, path, body)`, which returns `(status, answer)`.

### `protoncord.account` v1 (`account`, since 1.9)

What a plugin may read about the signed-in account itself, through the session the host borrows from Phoenix; the plugin never sees the token. Nothing in it changes the account or signs a device out. The call waits for Discord's answer, so make it from a task or a timer.

| Function | Needs | Does |
|---|---|---|
| `sessions(sink)` | `account: sessions` | The devices signed in to the account, as Discord gives them (`GET /auth/sessions`): `{"user_sessions": [{"id_hash", "approx_last_used_time", "client_info": {"os", "platform", "location"}}]}`. `id_hash` stays the same for a device while it is signed in. |

`PC_INVALID_STATE` before Phoenix has signed in (`PC_UNSUPPORTED` on a build whose send guard was not found), `PC_ERROR` when Discord refused; the host logs why, without what came back. It is interface 35.

In Rust: `host.account()?.sessions()`.

### `protoncord.render` v1 (`render`, since 1.9)

Changes how messages are drawn in chat: their text, a small line under them, or whether they are shown at all. Nothing is sent or saved; only this window draws them differently.

`set_renderer(renderer, user)` sets, or with `NULL` removes, the plugin's renderer. It is called with each message chat is about to draw: the channel, the message's ID, the server (0 when unknown) and a JSON object describing it:

```json
{"id": "...", "channel_id": "...", "guild_id": null,
 "author": {"id": "...", "username": "...", "global_name": null, "bot": false},
 "content": "...", "type": 0, "flags": 0, "timestamp": 1700000000000,
 "attachments": 0, "embeds": 0,
 "stickers": [{"id": "...", "name": "..."}]}
```

`timestamp` is when it was sent, in milliseconds since 1970; `attachments` and `embeds` are how many it has; `stickers` are its stickers, empty for most messages. It returns `PC_RENDER_PASS`, or `PC_RENDER_CHANGE` having written a JSON object, at most `PC_MAX_RENDER_OUTPUT` (64 KiB), with any of:

- `content`: markdown to draw in place of the message's text (at most 16 KiB);
- `accessories`: lines of small text drawn under the message (at most 8, each at most 300 characters);
- `hide`: `true` to take the message out of chat. Needs `messages: hide` as well; without it the rest of the answer still counts;
- `hide_media`: `true` to draw the message without its attachments and embeds;
- `hide_stickers`: `true` to draw the message without its stickers;
- `spans`: stretches of the text drawn in their own style, as `[{"start": 4, "end": 7, "color": "#ff8800"}]`. `start` and `end` are byte offsets into the answer's `content`, or into the text the renderer was given when it sets none. Each may have `color` and `background` (a CSS colour: `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `hsl()`, or a theme token's name such as `text-link`), and `bold`, `italic`, `underline` and `strikethrough` set to `true`. At most 256 a message; spans that overlap one before them, fall outside the text or style nothing are left out. A later renderer that changes the text keeps an earlier one's spans on their text, wherever it moved.

Keys the host does not know are ignored.

Spans style the text as drawn, after markdown: a span should cover text drawn as it is written, not markdown's own characters. The host keeps a line's spans with an invisible mark at the end of that line (after its last word when it ends in a link, an emoji or a mark), so a line with no word to follow has no spans drawn. A span over a whole link styles that link wherever chat draws it, since Phoenix draws a link as a text of its own. The site `render.spans` in `protoncord.features` says whether this Phoenix build can draw spans; where it cannot, and on hosts before spans were added, the rest of the answer still counts. Renderers from several plugins run in the order they were set, each given the text the one before it drew, and their small lines are drawn in that order.

Chat never waits for a renderer. It is asked on the host's own threads once for each revision of a message (its text, flags, attachments, embeds and stickers), and the message is drawn as it is until the answer arrives, then drawn again. Answers are kept, so a renderer is not asked again when the user scrolls back. `refresh()` asks again about every message on screen: call it when the plugin's options change, or whatever its answers depend on, such as a menu item that marks a message. A plugin that keeps a renderer waiting more than three seconds is ended. Conversations Secure Messaging protects are drawn by it and not given to renderers. The renderer ends when the plugin unloads, and chat is drawn as it was. Needs `messages: read` and `messages: display`; `refresh` needs `messages: display`.

In Rust: `host.render()?.set(|shown| ...)` with `Shown { channel, message, guild, json }`, returning `Option<String>`, and `host.render()?.refresh()`. The `render` module of `protonncord-plugin-kit` reads the JSON into a `Message`, with its `stickers`, and writes answers with `Change` (`hide_stickers` and `spans` among its fields, `Change::hide()`, `Change::hide_media()`, `Change::accessory(..)`, `Change::content(..)`); a `Span` is a byte range with its style, and `Span::colored(range, colour)` the common case; `change_content(json, |message| ...)` covers a renderer that only changes the text.

### `protoncord.header` v1 (`header`, since 1.9)

Changes the author line above a group of messages in chat: the name, its colour, short tags after it, and the time. Nothing is sent or saved; only this window draws them differently.

`set_decorator(decorator, user)` sets, or with `NULL` removes, the plugin's decorator. It is called with each message whose author line chat is about to draw: the channel, the message's ID, the server (0 outside one) and a JSON object describing it. The object holds what a renderer is told (see `protoncord.render`), with `guild_id` filled in (from the channel for messages loaded from history, which carry none), and:

```json
{"name": "Some One", "time": "Today at 12:00", "color": "#e91e63",
 "pinned": false, "nonce": "1300000000000000000", "webhook_id": null,
 "utc_offset": 60, "owner": false, "permissions": "1099511627775",
 "roles": [{"id": "1300000000000000001", "name": "Mods", "color": "#e91e63",
            "position": 4, "permissions": "8192", "hoist": true,
            "managed": false, "mentionable": true}]}
```

`name` and `time` are what the line shows, as decorators before this one left them. `color` is the name's colour, the first of them for a gradient, or `null` when it has none (outside servers it never has). `nonce` is the number the sender's client gave the message, when Phoenix kept it, which is seldom; otherwise `null`. `utc_offset` is the local time zone's offset from UTC, in minutes, at the message's time.

`owner`, `roles` and `permissions` describe the author in the message's server, as Phoenix's client state has them:

- `owner`: whether the author owns the server. Always `false` outside a server.
- `roles`: the author's roles, highest first (by `position`, then the lower ID), without `@everyone`. A role's `color` is `null` when it has none, and `permissions` is Discord's permission bits as a decimal string. `null` outside a server, and while Phoenix has not loaded the author as a member, which it does for authors of messages on screen soon after the channel opens; the line is asked about again once it has.
- `permissions`: `@everyone`'s permissions and the roles' together, as a decimal string, or `null` when `roles` is. Channel overwrites are not counted, and the owner and administrators are not given every permission: a decorator that wants that checks `owner` and the administrator bit (`1 << 3`).

Hosts from before `owner`, `roles` and `permissions` were added leave them out; read that as outside a server.

It returns `PC_HEADER_PASS`, or `PC_HEADER_CHANGE` having written a JSON object, at most `PC_MAX_HEADER_OUTPUT` (16 KiB), with any of:

- `name`: text to show in place of the name (one line, at most 128 bytes);
- `color`: `"#rrggbb"` for the name;
- `tags`: short texts shown after the name, before the time (at most 4, each at most 32 bytes);
- `time`: text to show in place of the time (one line, at most 128 bytes).

Decorators from several plugins run in the order they were set, each given the name and time the one before it left; a later colour wins, and tags are drawn in order. A name a decorator changes is drawn in the theme's `text-strong` colour when no decorator gives it one, so it loses the author's display name colours or effect.

Chat never waits for a decorator. It is asked on the host's own threads once for each revision of a message (what a renderer's answer depends on, and the name, time, colour and pin), and the line is drawn as it is until the answer arrives, then drawn again. `refresh()` asks again about every line on screen: call it when the plugin's options change. A plugin that keeps a decorator waiting more than three seconds is ended. Only the first message of a group has an author line, so only it is asked about; the compact message layout is not decorated yet. The decorator ends when the plugin unloads. Needs `messages: read` and `messages: display`; `refresh` needs `messages: display`.

In Rust: `host.header()?.set(|line| ...)` with `Headed { channel, message, guild, json }`, returning `Option<String>`, and `host.header()?.refresh()`. The `header` module of `protonncord-plugin-kit` reads the JSON into a `Headed` (with `owner`, `roles` as `Role`s and `permissions`; `permission::*` names the bits) and writes answers with `Decoration`; `Moment` breaks a time into its parts, and `assignments` and `assigned` read `who=value` settings.

### `protoncord.theme` v1 (`theme`, since 1.9)

Reads the themes and draws Phoenix differently on top of the active one. Phoenix's own colours come first, then the active theme's, then each plugin's layer, later plugins over earlier ones.

- `read(sink)` writes JSON: `{"active": "midnight-orchid", "themes": [{"id", "name", "description", "usable"}], "saturation": 1, "fonts": {"text", "code", "headings"}, "radius": null, "shadows": true, "text-size": 1}`. `active` is `null` with Discord's own colours. `saturation`, `fonts`, `radius`, `shadows` and `text-size` are what Phoenix is drawn with now, every layer applied. A font is `null` where Phoenix's own is used, `radius` is `null` where Phoenix's own corners are, and `shadows` is `true` for Phoenix's own shadows, `false` for none, or a colour as `#rrggbbaa`.
- `select(theme)` switches to the theme with that ID or name, ignoring case. An empty name switches to Discord's own colours. The choice is saved, as the Themes page saves it. Returns `PC_NOT_FOUND` when no theme has that name, and `PC_INVALID_STATE` for a theme that cannot be used.
- `color(token, rgba)` gives the colour a token is drawn in now, as `0xRRGGBBAA`, every layer applied. Returns `PC_NOT_FOUND` for a token Phoenix does not have.
- `set_layer(json)` replaces the plugin's layer. A layer takes these keys from [theme.json](themes.md#themejson): `base`, `colors`, `saturation`, `panels`, `fonts`, `radius`, `shadows` and `text-size`. A layer's `base` replaces the theme's, under the theme's colours, and each of its other keys wins over the theme's. An example is `{"colors": {"background-brand": "#e91e63"}, "fonts": {"text": "Segoe UI"}, "radius": 0, "text-size": 1.1}`. Empty text removes the layer. Returns `PC_INVALID_ARGUMENT` for JSON that is not a layer, such as an unknown key, a colour that cannot be read or a value out of range.

The layer ends when the plugin unloads. Needs `discord: interface`.

In Rust: `host.theme()?.read()?`, `.select("Midnight Orchid")?`, `.color("text-default")?` and `.set_layer(r#"{"saturation": 0.5}"#)?`.

### `protoncord.events` v1 (`events`, since 1.9)

What Discord's gateway tells Phoenix, and notifications.

`subscribe(kinds, handler, user)` replaces the plugin's subscription. `kinds` is `PC_EVENT_BIT(kind)` for each kind, ORed together. No kinds or no handler ends it, and so does unloading. Each event (`pc_event_v1`) has the account, channel, server, user and message it is about (0 where there is none), a `text` and a `previous` that depend on the kind, and `json`, the event's `d` as Discord sent it.

| Kind | `user` | `text` | Permission |
|---|---|---|---|
| `MESSAGE_CREATE` | author | content | `messages: read` |
| `MESSAGE_UPDATE` | author | new content; `previous` is the old | `messages: read` |
| `MESSAGE_DELETE` | author, if known | `previous` is the content | `messages: read` |
| `READ_STATE` | | `message` is the last one read | `messages: read` |
| `TYPING_START` | typer | | `account: conversations` |
| `PRESENCE_UPDATE` | user | `online`, `idle`, `dnd` or `offline` | `account: conversations` |
| `RELATIONSHIP_ADD`, `_REMOVE` | friend | name, if known | `account: conversations` |
| `GUILD_REMOVE` | | the server's name, if known | `account: conversations` |
| `CHANNEL_RECIPIENT_ADD`, `_REMOVE` | member | name, if known | `account: conversations` |
| `CHANNEL_DELETE` | | name, if known | `account: conversations` |
| `VOICE_STATE` | user | name, if known; `channel` is 0 once they left; `previous` is the channel they were in | `account: conversations` |
| `CALL_CREATE` | | | `account: conversations` |
| `READY` | | | `account: conversations` |

`previous` is set, with `PC_EVENT_PREVIOUS_KNOWN` in `flags`, when Phoenix had the message loaded or the host saw it arrive or change while a plugin wanted edits or deletes. A message the account deletes is gone from Phoenix before Discord's event comes, so only the second applies to it. A bulk delete arrives as one event a message. Subscribing to a kind the plugin lacks the permission for returns `PC_DENIED`.

For `VOICE_STATE`, `previous` is the ID of the channel the user was in, or `0` for none, once the host has seen them in voice or out of it. Phoenix does not say who was in voice when it started, so the first change of someone already there has no `previous`.

`READY` comes once, when the host has read the account's friends, servers and private conversations, and at once to a plugin that subscribes later. Its `json` is empty: `list` has what it read.

**Appended in 1.9:** `lookup` and `list` were added to the end of `pc_events_api_v1` after its first 1.9 release, which had 32 bytes and no `READY`, and then `set_notification_rules`, which makes it 56 bytes. Check `struct_size` before calling them; the Rust SDK does, and returns `PC_UNSUPPORTED` on a host without them.

`lookup(kind, id, sink)` writes what the host knows of one user (`PC_NAMED_USER`), conversation (`PC_NAMED_CHANNEL`) or server (`PC_NAMED_GUILD`) as JSON, or returns `PC_NOT_FOUND`. A user has `id`, `name` (your nickname for them, else their display name, else their username), `username`, `bot`, `avatar` (the hash of their avatar on Discord's CDN, `null` for Discord's default one), `relationship` (1 friend, 2 blocked, 3 incoming request, 4 outgoing, 0 none), `nickname` and `since`, when the relationship began as Discord writes times (`2020-01-02T03:04:05.678000+00:00`), or null. A conversation has `id`, `name`, `type`, `guild`, `recipients` and `voice`, who is in it now. A server has `id`, `name`, and the hashes of its `icon` and `banner` (`null` where it has none). `avatar`, `icon` and `banner` were added after the first 1.9 release; read a missing one as unknown. `list(kind, sink)` writes a JSON array of the same: every relationship, every DM and group DM, or every server. Both need `account: conversations`. The host learns names from what Phoenix receives: the lists it reads at `READY`, and servers, channels, members and messages as they arrive.

Events arrive in the order Phoenix applied them, one at a time, on a thread of the plugin's own; Phoenix never waits for them. A plugin that falls more than 4096 events behind misses the newest, and the log says so.

`notify(title, body, sound, volume)` shows a Windows notification. With `volume` above 0 it also plays `sound`, a file in Windows' Media folder by name, such as `Windows Notify.wav`. A plugin may show 5 notifications in 10 seconds; past that, `PC_CONFLICT`. Needs `discord: notifications`. Under `cargo xtask` tests it only logs.

`set_notification_rules(rules)` replaces the plugin's rules for Phoenix's own notifications, as JSON: `{"silence": ["user id", ...], "once": {"dms": true, "groups": false}, "ignore_calls": ["id", ...]}`. Messages from a silenced user show no notification, play no sound and do not count toward unread or mention badges; they still show in chat. A DM or group DM under `once` notifies for its first message, and stays quiet until the account reads it (Phoenix sends a read receipt, or another device's arrives) or writes in it. A call in a DM or group DM whose channel ID is under `ignore_calls`, or in a DM with a user listed there, does not ring the account: the host takes the account out of the call's `ringing` before Phoenix applies `CALL_CREATE` or `CALL_UPDATE`, so Phoenix shows no incoming call and plays no ring. Nothing is sent; the others see it ring unanswered. Phoenix is asked first: the rules only take away what it would have shown. The rules of every plugin add up. `{}` clears them, and so does unloading. Needs `discord: notifications`; `PC_INVALID_ARGUMENT` for anything else in the JSON, and `PC_UNSUPPORTED` when this Phoenix build's notification hooks were not found, which the plugin's page then lists as missing.

On a build with no place to read events from, a subscription is kept and answers `PC_OK`, but no event comes: **ProtonnCord → Diagnostics** says why.

In Rust: `host.events()?.subscribe(event_bit(EVENT_MESSAGE_DELETE), |event| ...)` with `Event { kind, account, channel, guild, user, message, text, previous: Option<&str>, json }`, `.notify(title, body, sound, volume)`, `.lookup(NAMED_USER, id)` and `.list(NAMED_GUILD)`, which return the JSON as a `String`, and `.set_notification_rules(json)`.

### `protoncord.expressions` v1 (`expressions`, since 1.9)

How Phoenix offers emojis, stickers and GIFs, changed by rules. The host applies them in Phoenix's own code, so nothing waits on the plugin while the user types or picks.

`set_rules(json)` replaces the plugin's rules with a JSON object, at most `PC_MAX_EXPRESSION_RULES` (64 KiB). Empty text removes them, and so does unloading. Version 1 knows these keys:

| Key | Value | What it does |
|---|---|---|
| `emoji_autocomplete` | `{"servers": "none"}` | Typing `:name` in the message box offers only standard emojis. The list is as long as before. `"all"` is Phoenix's own way. |
| `emoji_autocomplete` | `{"favorites": "first"}` | The account's favourite emojis that match come first, each group in Phoenix's order, and the list is as long as before. A favourite Phoenix would have cut from the list can come into it. The host reads the favourites from the account's settings when the rule is set and again, at most every 30 seconds, while the list is shown, so a new favourite shows a little later. `"mixed"` is Phoenix's own way. Both keys can be given in one object. |
| `gif_picker` | `{"pick": "insert"}` | Picking a GIF puts its link in the message box at the cursor, and nothing is sent. Phoenix puts it in itself. `"send"` is Phoenix's own way. |
| `sticker_picker` | `{"pick": "insert"}` | Picking a sticker, in the picker or from the suggestions while typing, closes the picker, sends nothing and types the sticker's link (`https://media.discordapp.net/stickers/<id>.<png, gif or json>`) into the message box a moment later. The pick is the user's click: the plugin needs neither `messages: rewrite` nor a click of its own, as `insert_text` does. `"send"` is Phoenix's own way. |

When several plugins give rules, the strictest wins. `PC_INVALID_ARGUMENT` for text that is not such an object, such as an unknown key; a rule this Phoenix build has no place for is kept and does nothing, and the plugin's page lists it as missing (**ProtonnCord → Diagnostics** says why, and `protoncord.features` reports the sites `expressions.emoji_autocomplete`, `expressions.gif_pick` and `expressions.sticker_pick`). Needs `discord: interface`.

In Rust: `host.expressions()?.set_rules(r#"{"emoji_autocomplete": {"servers": "none"}, "gif_picker": {"pick": "insert"}}"#)?` and `.clear()?`.

`react(channel, message, emoji, flags)` adds a reaction to a message as the user, or takes the user's reaction off with `PC_REACT_REMOVE`. Phoenix does it with its own reaction action, the one its hover bar and picker use, so the reaction shows at once and Phoenix sends it. The emoji is a standard emoji as text (`💀`), or a server emoji as `name:id`, `a:name:id` for an animated one, or its markdown `<:name:id>`. The call returns when Phoenix has been asked; Phoenix reacts on its own thread a moment later and logs it.

- Needs `discord: interface` and `messages: send`.
- `PC_INVALID_ARGUMENT` for an emoji that is none of those, a zero ID or unknown flags.
- `PC_CONFLICT` after five reactions in five seconds. A call refused as invalid or unsupported does not count.
- `PC_UNSUPPORTED` when this Phoenix build has no reaction action or chat pane render that was found (`protoncord.features` reports `expressions.react`).
- Nothing happens, with a warning in the log, before Phoenix has shown a conversation.

`react` was appended to the v1 table in ABI 1.9 (method 411); a plugin checks `struct_size` before calling it, which the Rust wrapper does. In Rust: `host.expressions()?.react(channel, message, "💀")?` and `.unreact(...)`.

`favorites(kind, sink)` writes the account's favourites of one kind as JSON, read from its settings on Discord (at most 30 seconds old):

- `PC_FAVORITE_GIFS`: an array of `{"url", "src", "format", "width", "height"}`, the latest first. `url` is the link Discord shows, `src` the media file (format 1 an image, 2 a video).
- `PC_FAVORITE_EMOJIS`: an array of strings, each a standard emoji's name or a server emoji's ID.
- `PC_FAVORITE_STICKERS`: an array of sticker IDs as strings.

`server(guild, sink)` writes a server's own emojis and stickers, as Discord gives them to its members: `{"emojis": [{"id", "name", "animated"}], "stickers": [{"id", "name", "format_type"}]}`. `PC_NOT_FOUND` for a server the account is not in.

Both run on Phoenix's signed-in session (the host never exposes it), so they block: call them from a task or a handler. `PC_INVALID_STATE` before Phoenix has made a signed-in request or when Discord does not answer, `PC_UNSUPPORTED` on a build whose send guard was not found; `PC_INVALID_ARGUMENT` for an unknown kind or a zero ID. Both need `account: expressions`. They were appended to the v1 table in ABI 1.9 (methods 412 and 413) after `react`; the Rust wrapper checks `struct_size`. In Rust: `host.expressions()?.favorites(FAVORITE_GIFS)?` and `.server(guild)?`, which return the JSON as a `String`.

### `protoncord.profiles` v1 (`profiles`, since 1.9)

The profiles Phoenix receives, and how they are shown. Phoenix asks Discord for a profile (`GET /users/{id}/profile`) when one is opened; the host gives it to the hooks before Phoenix reads it, so the popout, the full profile and the DM side panel all show what they change. Nothing is sent or saved on Discord.

`set_hook(hook, user)` sets, or with `NULL` removes, the plugin's hook. It is called with each profile Phoenix receives: the account, whose profile it is, the server it was asked for (0 outside one) and the profile as JSON, as Discord sent it with what earlier hooks changed (`user`, `user_profile` with `bio`, `accent_color` and `theme_colors`, `connected_accounts`, `badges`, `guild_member_profile`, `premium_type` and the rest). The account's own profile is never given to hooks, so Phoenix's profile editor starts from what the account has.

It returns `PC_PROFILE_PASS`, or `PC_PROFILE_CHANGE` having written a JSON object, at most `PC_MAX_PROFILE_OUTPUT` (64 KiB), with any of:

- `lines`: small text added under the bio (at most 8, each one line of at most 300 characters, Discord markdown);
- `theme`: `[primary, accent]` as `0xRRGGBB` numbers for the profile's theme colours, or `null` for none.

Keys the host does not know are ignored. Phoenix themes every Nitro profile, from its colours or, without them, from its avatar, and no other. So a profile given colours is shown as a Nitro one, and a profile shown with `"theme": null` as one without Nitro; its badges stay. A server profile's own colours are left; `null` takes them away too. Hooks from several plugins run in the order they were set. Phoenix waits for them while it reads the profile, so a hook must be quick; one that takes more than three seconds is ended. A change shows on profiles Phoenix receives after the hook is set. Needs `account: profiles` and `discord: interface`.

`get(user, sink)` writes the last profile Phoenix received for a user since it started, as Discord sent it, or returns `PC_NOT_FOUND`. Needs `account: profiles`.

`protoncord.features` reports the site `profiles.received`.

In Rust: `host.profiles()?.set(|profile| ...)` with `Received { account, user, guild, json }`, returning `Option<String>`; `.clear()` and `.get(user)`. The kit's `cdn` module makes links to images on Discord's CDN from their hashes: `cdn::avatar`, `cdn::banner`, `cdn::guild_icon` and `cdn::guild_banner`, and `cdn::profile_images` reads a profile's avatar and banner. The `authors` module of `protonncord-plugin-kit` keeps what a plugin reads from authors' profiles: `Profiled::new(read)` with `.get(profiles, user)`, and `.recheck(profiles)`, true when something changed, to call from a timer before `header.refresh()`; `pronouns(profile)` and `badges(profile)` read them.

### `protoncord.navigation` v1 (`navigation`, since 1.9)

The channel open in Phoenix's main view, and the channel Phoenix opens when it starts.

- `current(&channel)` writes the channel or DM open now. `PC_NOT_FOUND` before the user has opened one in this session (Phoenix starts on Friends). Needs `account: conversations`.
- `watch(handler, user)` sets, or with `NULL` removes, the plugin's watcher. It is called with the channel open now, then with each channel the user opens, on a host thread of the plugin's own; Phoenix never waits for it. A channel opened beside the main view does not count. The return value is ignored. The watch ends when the plugin unloads. Needs `account: conversations`.
- `set_start_channel(channel)` names the channel Phoenix opens when it next starts, as a `discord://-/channels/@me/<channel>` link would; 0 clears it. It stays until changed and is used only while the plugin is switched on. A start with a link or a share of its own (`discord://...`, `--url`, `--share-...`) keeps it. Needs `discord: interface`.

A plugin cannot yet move the running window to a channel: Phoenix opens one only from inside its own interface code, and links it is handed go to whichever Phoenix owns the shared data folder. On a build without the channel operation, `watch` and `set_start_channel` are kept and answer `PC_OK`, but no channel is heard of and the start channel waits for a build that has it; `current` answers `PC_UNSUPPORTED` (**ProtonnCord → Diagnostics** says why).

In Rust: `host.navigation()?` with `current()` (`Option<u64>`), `watch(|channel| ...)`, `unwatch()` and `set_start_channel(channel)`.

### `protoncord.presence` v1 (`presence`, since 1.9)

The activities the account shows, as Phoenix sends them to Discord's gateway: games, Spotify, the custom status, and any a plugin adds.

`set_hook(hook, user)` sets, or with `NULL` removes, the plugin's hook. It is called with each presence Phoenix sends: the account and the presence as JSON (`status`, `since`, `afk` and `activities`, with what earlier hooks changed). It returns `PC_PRESENCE_PASS`, or `PC_PRESENCE_CHANGE` having written `{"activities": [...]}`, at most `PC_MAX_PRESENCE_OUTPUT` (64 KiB): the activities to send in place of the ones it was given. So a hook adds an activity by sending the list with it, and hides one by leaving it out. At most `PC_MAX_PRESENCE_ACTIVITIES` (16). Each activity needs a `name` (1 to 128 characters) and a `type` from 0 to 6 (Playing, Streaming, Listening, Watching, Custom, Competing, Hang Status); its other keys are Discord's (`details`, `state`, `url`, `application_id`, `timestamps`, `assets`, `party`, `buttons` with `metadata.button_urls`, and the rest). An answer with anything else is not used and the presence goes as it was. Status, `since` and `afk` stay Phoenix's. Hooks from several plugins run in the order they were set. Phoenix waits for them while it sends, so a hook must be quick. Needs `discord: requests`.

Setting or removing a hook sends the presence again, so the change shows within a few seconds. `refresh()` does the same when the plugin's own activities changed, such as a setting; several close together go once, and the host sends at most one every four seconds.

`get(sink)` writes the last presence sent, with the hooks' changes, or returns `PC_NOT_FOUND` before Phoenix has sent one. Needs `discord: requests`.

Discord shows an activity other than the custom status to others only while the account's **Activity Privacy → Share my activity** is on; otherwise it keeps it hidden. On a build without gateway presence the hook is kept and answers `PC_OK` but is never called, and `get` and `refresh` answer `PC_UNSUPPORTED` (**ProtonnCord → Diagnostics** says why). `protoncord.features` reports the site `presence.gateway`.

In Rust: `host.presence()?.set(|presence| ...)` with `Presence { account, json }`, returning `Option<String>`; `.clear()`, `.refresh()` and `.get()`. The kit's `presence` module edits the list (`presence::edit(json, |activities| ...)`), names the types, leaves activities out (`presence::without(json, is_spotify)`), and has `Toggle`, a plugin whose composer button hides some activities, which GameActivityToggle and SpotifyActivityToggle are.

### `protoncord.sound` v1 (`sound`, since 1.9)

Short sounds played through Phoenix when the plugin asks. Every function needs `discord: notifications`. To play a file in place of one of Phoenix's own sounds, use [`protoncord.audio`](#protoncordaudio-v1-audio-since-19).

`play(clip, volume, flags)` plays a WAV or MP3 clip at `volume` percent (0 to 100, more is 100), alongside whatever else is playing, and returns once the clip is decoded. WAV may be 8, 16, 24 or 32-bit PCM or 32 or 64-bit float, at 8 to 192 kHz; more than two channels keep the first two. MP3 (MPEG-1 or 2 layer III, after any ID3 tag) is decoded by Windows' own MP3 decoder, given only the frames the host found and checked. A clip is at most `PC_MAX_SOUND_BYTES` (8 MiB) and `PC_MAX_SOUND_SECONDS` (30) long. With `PC_SOUND_FOCUSED_ONLY` in `flags`, it plays only while Phoenix's window is in front.

- `PC_INVALID_ARGUMENT` for audio the host cannot read, a clip too big or too long, or flags it does not know; the log says why.
- `PC_CONFLICT` while `PC_MAX_SOUNDS_PLAYING` (16) of the plugin's clips play.
- `stop()` stops the plugin's clips; unloading stops them too.

`add_key_sound(kind, clip, volume)` gives the host a clip, at most `PC_MAX_KEY_SOUND_MS` (2000) long, to play at `volume` percent each time a key of `kind` is pressed in Phoenix's windows. The plugin is never told of keys: the host keeps the clips and plays them as Phoenix's UI thread takes each key from its queue, once a key however long it is held. With several clips for a kind, one is picked at random. The kinds are `PC_SOUND_KEY_OTHER`, `PC_SOUND_KEY_BACKSPACE`, `PC_SOUND_KEY_ENTER`, `PC_SOUND_KEY_CAPS_LOCK` and `PC_SOUND_KEY_ARROW`. Backspace and Enter play the other keys' clips when the plugin gave none of their own; Caps Lock and the arrows play only their own; Shift, Ctrl, Alt, the Windows keys and the volume and media keys play none. At most `PC_MAX_KEY_SOUNDS` (32) a plugin, then `PC_CONFLICT`. `clear_key_sounds()`, or unloading, removes them.

Under a test (`PROTONCORD_TEST_INPUT`), every clip plays for half a second at most, at 5% at most, and the host logs each one played: what it was, how long it played of how long, its format and its volume. Outside a test only the first is logged.

In Rust: `host.sound()?` with `play(&bytes, volume, flags)`, `stop()`, `add_key_sound(kind, &bytes, volume)` and `clear_key_sounds()`. The kit's `sounds` module fetches Equicord's clips from its Equibored repository once (`Clips::get("moyai/moyai.mp3")`, which needs `net: raw.githubusercontent.com`), reads and writes small WAV files, and turns a setting's text into a volume (`percent`) or a number (`number`).

### `protoncord.chat` v1 (`chat`, since 1.9)

Acting on the messages in chat as the user, and showing messages only the user sees.

`edit_message(channel, message, edit)` edits a message through Discord's API as the signed-in account, the way Phoenix's own requests go. `edit` is a JSON object, at most `PC_MAX_CHAT_EDIT` (16 KiB), with one or both of:

| Key | Value |
|---|---|
| `content` | The message's new text, at most 4000 characters. Only the user's own messages. |
| `flags` | The message's flags as a number. Discord lets the author, and those who may manage messages, change `PC_MESSAGE_FLAG_SUPPRESS_EMBEDS` (4); the other flags stay as they were. |

Phoenix shows the edit when Discord tells it, as it does an edit made on another device.

- Needs `messages: send`.
- `PC_INVALID_ARGUMENT` for a zero ID or an object with anything else in it, and when Discord refuses the edit as malformed.
- `PC_DENIED` for new text in a conversation **Secure Messaging** protects (it would leave unencrypted), and when Discord says the account may not edit the message.
- `PC_NOT_FOUND` when Discord has no such message; `PC_INVALID_STATE` before Phoenix has signed in, or `PC_UNSUPPORTED` on a build whose send guard was not found.
- The call waits for Discord's answer, so a plugin calls it from a menu click or a task, not while it must answer quickly.

`jump(channel, message)` moves Phoenix's main view to `message` in `channel` and marks it, as a click on a reply's quote does. For a channel that is not open, Phoenix's client is asked to open it, but the window does not follow yet: it stays on the channel it shows (see [Navigation](phoenix-internals.md#navigation-implemented-nativehostsrcnavigationrs)). 0 shows the channel's newest messages. Phoenix shows the messages around any ID, so the channel's own ID shows its first messages. It returns once Phoenix has been asked. Needs `discord: interface`. `PC_UNSUPPORTED` when this Phoenix build cannot move chat (**ProtonnCord → Diagnostics**, site `chat.jump`); `PC_INVALID_STATE` before Phoenix has a window.

`history(channel, query, sink)` writes up to `PC_MAX_CHAT_HISTORY` (50) of a channel's messages as Discord's JSON array, newest first. `query` is a JSON object with at most one of `before`, `after` or `around` (a message ID, as a string or a number) and a `limit` from 1 to 50; `{}` gives the newest 50.

`search(channel, query, sink)` runs Discord's search in one channel and writes `{"total_results": n, "messages": [...]}`, at most 25 messages a page. `query` takes `author_id` and `mentions` (user IDs), `sort_order` (`"desc"`, the default, or `"asc"`) and `offset`. `PC_NOT_FOUND` when Discord is still indexing the channel.

Both read as the signed-in account, need `messages: read` and block until Discord answers. In a conversation Secure Messaging protects, each message keeps only `id`, `channel_id`, `author`, `timestamp`, `edited_timestamp`, `type`, `flags` and `message_reference`. `PC_INVALID_ARGUMENT` for a query with anything else in it.

`jump`, `history` and `search` were appended to the table in 1.9: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on an older host).

#### Local messages

`show_local(channel, local, id)` shows a message in `channel` that only this client has, the way Discord shows an app's answer meant for one person: marked "Only you can see this message", with Dismiss to take it away. Nothing is sent: Discord never has it and no one else sees it. It shows from a bot named after the plugin, and writes its ID to `id`. `local` is a JSON object:

| Key | Value |
|---|---|
| `content` | Its text, markdown as in any message, at most `PC_MAX_LOCAL_TEXT` (4000) bytes. Needed by `show_local`. |
| `name` | The name it shows from, 1 to 32 characters. The plugin's name when left out. |

`update_local(channel, message, local)` gives one of the plugin's local messages new `content`, `name` or both. Phoenix shows it again whole, with no "(edited)", so a plugin can show its progress in one message as it works. `hide_local(channel, message)` takes it away.

- Each needs `messages: display`.
- `PC_INVALID_ARGUMENT` for a zero channel or an object with anything else in it.
- `PC_NOT_FOUND` for a message the host no longer has: it keeps the last 256 shown. `PC_DENIED` for another plugin's.
- `PC_UNSUPPORTED` on a build whose `MESSAGE_CREATE` handler was not found (**ProtonnCord → Diagnostics**, site `event_message_create`).

Phoenix puts a message in chat when it applies a dispatch from Discord's gateway. The host hands it its own `MESSAGE_CREATE`, `MESSAGE_UPDATE` and `MESSAGE_DELETE` with the next dispatch that comes. When none comes within a moment, the host sends each signed-in account's presence again unchanged, on that account's own connection, which Discord answers, at most once every three seconds: a change shows within a few seconds, and several close together show as one. A change still waiting after a minute, with Discord unreachable, is dropped and logged; one waiting five seconds is logged with why. The functions return once the change is queued.

These three were appended to the table after `search`: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on an older host).

In Rust: `host.chat()?.set_flags(channel, message, flags)?`, `.edit_content(channel, message, "text")?`, `.edit_message(channel, message, json)?`, `.jump(channel, message)?`, `.history(channel, r#"{"limit":1}"#)?`, `.search(channel, r#"{"author_id":"..."}"#)?`, `.show_local(channel, name, "text")?` (an empty name for the plugin's), `.update_local(channel, message, "text")?` and `.hide_local(channel, message)?`.

### `protoncord.audio` v1 (`audio`, since 1.9)

Phoenix's sounds: notifications, ringing, voice and the rest.

- `set_sound(name, bytes)` makes Phoenix play `bytes` wherever it plays the sound `name`, until the plugin gives it empty bytes or unloads. `name` is Phoenix's file name without `.mp3`, at most `PC_MAX_SOUND_NAME` (64) characters of `a-z`, `0-9` and `_`: `message1`, `mute`, `call_ringing`, `user_join` and so on. The file is MP3, WAV, Ogg Vorbis, FLAC or M4A, at most `PC_MAX_SOUND_BYTES` (8 MiB). When two plugins set one sound, the later one plays. `PC_INVALID_ARGUMENT` for a name or file outside these; `PC_CONFLICT` once this run has taken 64 MiB of files. Needs `discord: notifications`.
- `use_sound(name, other)` makes Phoenix play its own sound `other` wherever it plays the sound `name`, such as `call_ringing_beat` for `call_ringing`, until the plugin gives an empty `other` or unloads. Both are sound names as above; a name Phoenix has no sound for plays nothing. When two plugins set one sound, the later one plays, whether a file or another sound. It was appended to the table in 1.9: check `struct_size` (the Rust SDK returns `UNSUPPORTED` on an older host). Needs `discord: notifications`.
- `choose_file(name, bytes)` shows the Windows Open dialog for a sound file and writes its name and contents to the two sinks. The user picks the file; the plugin sees only that one. `PC_CANCELLED` when the user closes it, `PC_INVALID_ARGUMENT` for a file that is not a sound or is too large, `PC_CONFLICT` with two of the plugin's dialogs open. It waits for the user, so call it from a button, not while Phoenix waits. Needs `discord: notifications` and `desktop: dialogs`, as every window of the host's a plugin opens.

The sounds and their names are listed in [CustomSounds](plugins.md#customsounds). Without this Phoenix build's sound loader, `set_sound` and `use_sound` keep what they are given and answer `PC_OK`, and Phoenix plays its own sounds (**ProtonnCord → Diagnostics** says why).

In Rust: `host.audio()?` with `set_sound(name, bytes)`, `use_sound(name, other)` and `choose_file()` (`Option<ChosenFile>`); `sound_kind(bytes)` names a file's kind.

### `protoncord.uploads` v1 (`uploads`, since 1.9)

The files the user attaches to a message, before they are uploaded.

`set_hook(hook, user)` sets, or with `NULL` removes, the plugin's upload hook. It is called with each file of a message the user sends: the account, the channel, and the file (`pc_file_v1`: its name, its type such as `image/png` or empty when not known, its contents, and whether it is a spoiler). It returns `PC_UPLOAD_PASS`, or `PC_UPLOAD_REPLACE` having written the file's new name to `name`, its new contents to `bytes`, or both; what it does not write stays as it was. A name is at most `PC_MAX_UPLOAD_NAME` (255) bytes, with no folders and none of the characters Windows refuses in file names; contents are 1 byte to `PC_MAX_UPLOAD_FILE` (32 MiB). An answer outside these is not taken, and the log says so. Hooks from several plugins run in the order they were set, each given what the one before it left.

- Files go to hooks only outside conversations Secure Messaging protects, and only files of at most `PC_MAX_UPLOAD_FILE`; larger files are uploaded as they are.
- While any plugin has a hook, Phoenix's uploads of new attachments stay on this computer, under random names, and the host uploads each file when the message is sent, as the hooks left it. A message with files takes as long to send as its files take to upload. An attachment added before the hook was set is uploaded as it was.
- Phoenix may have changed a file before the hook sees it: it converts some images to WebP and keeps their name.
- The message waits for the hook: a plugin that keeps it waiting more than 20 seconds is ended, and the file goes as it was.

The hook ends when the plugin unloads. Needs `messages: rewrite` and `messages: files`. When this Phoenix build's send path was not found, the hook is kept and answers `PC_OK` but is never called, and files go as Phoenix uploads them (**ProtonnCord → Diagnostics** says why).

In Rust: `host.uploads()?.set(|file| ...)` with `Upload { account, channel, name, mime, bytes, spoiler }`, returning `Option<Replacement { name, bytes }>`, and `.clear()`. `is_upload_name` and `file_extension` help with names.

### `protoncord.channels` v1 (`channels`, since 1.9)

Servers, their roles, and the roles of their members, as Phoenix holds them. Nothing is asked of Discord: a plugin learns only what Discord already sent Phoenix, so a member Phoenix has not loaded is `PC_NOT_FOUND`. Each call writes JSON to the sink; IDs are strings.

- `guild(guild, sink)`: `id`, `name`, `owner_id`, `owner_name`, `icon`, `description`, `vanity_url_code`, `premium_tier`, `premium_subscription_count`, `verification_level`, `roles`, `members_loaded`, `member_count` and `online_count`. `roles` is highest first, each with `id`, `name`, `color` (`#rrggbb` or `null`), `position`, `permissions` (a string of bits), `hoist`, `managed` and `mentionable`; `@everyone` has the server's ID. The counts are `null` until Phoenix has shown the server's member list, which carries them. Names are `null` when the host has not seen them.
- `member(guild, user, sink)`: `owner`, `roles` (IDs) and `permissions`, the server-wide permissions their roles give (channel overwrites are not counted). `PC_NOT_FOUND` until Phoenix has loaded the member, as it does for the member list and the authors in chat.
- `guilds(sink)`: every server Phoenix holds, `[{"id", "name"}]` by name.
- `channel(channel, sink)`: `id`, `guild_id` (`null` for a DM), `name` and `type`, Discord's channel type. `PC_NOT_FOUND` for a channel the host has not seen.

`PC_UNSUPPORTED` when this Phoenix build's client state cannot be read (**ProtonnCord → Diagnostics** says why). Needs `account: conversations`.

It is a new table, not added to an older one, at interface index 31.

In Rust: `host.channels()?` with `guild(id)`, `member(guild, user)`, `guilds()` and `channel(id)`, each a `Result<String, Status>`. The kit's `servers` module parses them (`servers::guild`, `servers::member`, `servers::channel_guild`) and names the permission bits in Discord's order (`servers::permission_names`).

### `protoncord.member_list` v1 (`member_list`, since 1.9)

Changes the member rows of a server's member list: the name, its colour and short tags after it. Nothing is sent or saved; only this window draws them differently.

`set_decorator(decorator, user)` sets, or with `NULL` removes, the plugin's decorator. It is called with each member whose row the list is about to draw: the server, the member's user ID, the channel whose list it is, and a JSON object:

```json
{"guild_id": "1300000000000000000", "channel_id": "1300000000000000001",
 "id": "1300000000000000002", "name": "Some One", "color": "#e91e63",
 "status": "idle", "bot": false, "owner": false, "permissions": "8192",
 "roles": [{"id": "1300000000000000003", "name": "Mods", "color": "#e91e63",
            "position": 4, "permissions": "8192", "hoist": true,
            "managed": false, "mentionable": true}],
 "presence": {"status": "idle", "client_status": {"mobile": "idle"},
              "activities": [{"type": 2, "name": "Spotify", "details": "Song", "state": "Artist"}]},
 "communication_disabled_until": null}
```

- `name` and `color`: what the row shows, as decorators before this one left them. `color` is `null` when the name has none.
- `status`: the status the row shows, `online`, `idle`, `dnd` or `offline`.
- `owner`, `roles` and `permissions`: as `protoncord.header` gives them for an author.
- `presence`: the last presence Discord sent for them since a member list decorator was set (in the member list, member chunks and `PRESENCE_UPDATE`), or `null` before one came. `client_status` has their status on each kind of device they are on: `desktop`, `mobile`, `web` or `embedded` (a console). Each activity keeps `type`, `name`, `details`, `state`, `application_id`, `sync_id`, `party`, `timestamps` and `assets` where Discord sent them.
- `communication_disabled_until`: when their timeout ends, as Discord writes it (`2030-01-01T00:00:00+00:00`), or `null`. Discord leaves it after the timeout has ended, so compare it with the time now.

It returns `PC_MEMBER_LIST_PASS`, or `PC_MEMBER_LIST_CHANGE` having written a JSON object, at most `PC_MAX_MEMBER_LIST_OUTPUT` (16 KiB), with any of:

- `name`: text to show in place of the name (one line, at most 128 bytes);
- `color`: `"#rrggbb"` for the name;
- `tags`: short texts shown after the name, each after a ` · ` (at most 4, each at most 32 bytes);
- `subtitle`: text for the line under the name, where Phoenix shows a custom status or an activity (one line, at most 128 bytes), or `""` for no line. Phoenix draws it as a custom status's text, without an emoji or icon. Without `subtitle` the line is Phoenix's own.

Decorators from several plugins run in the order they were set, each given the name the one before it left; a later colour wins, tags are drawn in order, and the last `subtitle` given wins. Tags are part of the name: they take its colour and its display name font, and a row too narrow for both cuts them off with an ellipsis, as Phoenix cuts long names. A name Phoenix draws with a role's gradient keeps the gradient whatever colour is answered.

The list never waits for a decorator. It is asked on the host's own threads once for each revision of a member (the name, colour, status, roles, presence, timeout and channel), and the row is drawn as it is until the answer arrives, then drawn again. `refresh()` asks again about every row: call it when the plugin's options change, or as a time it shows moves on. A plugin that keeps a decorator waiting more than three seconds is ended. The headings of the list (a role's, **Online**, **Offline**) are not decorated. The decorator ends when the plugin unloads. Needs `account: conversations` and `discord: interface`; `refresh` needs `discord: interface`. Without the member list in this Phoenix build the decorator is kept and answers `PC_OK` but is never asked (**ProtonnCord → Diagnostics** says why, and `protoncord.features` reports the interface). The line under the name is a separate part, **Member list lines**: without it in a build, `subtitle` is ignored and the rest still works.

In Rust: `host.member_list()?.set(|row| ...)` with `Listed { guild, member, channel, json }`, returning `Option<String>`, and `host.member_list()?.refresh()`. The `member_list` module of `protonncord-plugin-kit` reads the JSON into a `Listed` (with `Presence` and `Role`s) and `iso_millis` reads a time such as `communication_disabled_until`; answers are written with the `header` module's `Decoration`, whose `time` is ignored here, and whose `subtitle` is used only here.

### `protoncord.lists` v1 (`lists`, since 1.9)

The channel list of a server: a plugin can show its channels under other names. Only the list changes; the channel keeps its name everywhere else, and nothing is sent or saved.

- `set_channel_namer(namer, user)` sets, or with `NULL` removes, the plugin's namer. It is called with each channel the list is about to show under a name it has not been asked about: the channel's ID, 0, 0 and the JSON object `{"id", "type", "name"}`, with the ID as a string, Discord's channel type (0 text, 2 voice, 4 category, 5 announcement, 13 stage, 15 forum and so on) and the name the list would show. It returns `PC_LISTS_PASS`, or `PC_LISTS_CHANGE` having written the name to show: one line of at most `PC_MAX_CHANNEL_NAME` (200) bytes. Other answers are ignored. Namers from several plugins run in the order they were set, each given the name the one before it left.
- `refresh()` drops every answer: call it when the plugin's options change. Needs `discord: interface`.

Phoenix builds the list on its own threads whenever something in it changes: a message, someone joining a voice channel, the channel opened. Answers are kept, so a namer is asked about a channel once per name. A channel not asked about yet waits for its answer a short while (150 ms); when a namer is slower, the list is built with Phoenix's name and shows the answer from its next build. The same goes for `refresh()` and for removing the namer: the list shows the new names, or Phoenix's own, the next time Phoenix builds it, which in a busy server is within seconds. The namer runs on a host thread; a plugin that keeps it waiting more than three seconds is ended. It ends when the plugin unloads. `set_channel_namer` needs `discord: interface` and `account: conversations`.

When this Phoenix build's channel list was not found, the namer is kept and answers `PC_OK` but is never asked (**ProtonnCord → Diagnostics** says why, and `protoncord.features` reports the interface).

It is a new table, not added to an older one, at interface index 41.

In Rust: `host.lists()?` with `set_channel_namer(|listed| ...)` (`ListedChannel { channel, json }`, returning `Option<String>`), `clear_channel_namer()` and `refresh()`.

### `protoncord.overlay` v1 (`overlay`, since 1.9)

Surfaces a plugin draws on over Phoenix's window: a card in a corner, a palette in the middle, a pet that follows the mouse. Each surface is a layered window of the host's, owned by Phoenix's main window, so it moves, minimises and closes with it, stays above it and opens on the same desktop. Every function needs `discord: interface`.

- `show(surface, placement)` shows the surface named `surface` (1 to `PC_MAX_OVERLAY_NAME` (64) printable ASCII characters), or places one already shown again. A plugin has at most `PC_MAX_OVERLAY_SURFACES` (8) at once, then `PC_CONFLICT`. Nothing is on screen until the surface is drawn.
- `draw(surface, drawing)` replaces what the surface shows. `PC_NOT_FOUND` for a surface that is not shown. The host draws each surface at most `PC_MAX_OVERLAY_FRAMES` (60) times a second; drawings in between are merged into the next.
- `hide(surface)` removes it. Unloading removes every surface and image of the plugin.
- `add_image(bytes, width, height, id)` gives the host an image to draw and writes its ID: PNG or JPEG bytes with a width and height of 0 (at most 4 MiB), or `width * height` RGBA pixels, four bytes each, not premultiplied, at most `PC_MAX_OVERLAY_IMAGE_SIDE` (4096) a side and `PC_MAX_OVERLAY_IMAGE_PIXELS` (4 Mi) in all. A plugin holds at most `PC_MAX_OVERLAY_IMAGES` (64) images and `PC_MAX_OVERLAY_IMAGE_MEMORY` (64 MiB) of decoded pixels, then `PC_CONFLICT`. `remove_image(id)` takes one back.
- `set_handler(handler, user)` sets, or with `NULL` removes, the handler told of input on the plugin's surfaces: `(user, kind, surface, json)`, on a host thread of the plugin's own, in order. At most 256 wait; past that, new ones are dropped.
- `window(sink)` writes Phoenix's window as `{"width", "height", "scale", "front", "cursor"}`: its inside in logical pixels, its display's scaling, whether it (or one of the surfaces) is the window in front, and where the mouse last was over it as `{"x", "y"}`, or `null` when it is not over it. The mouse is known from the moves Phoenix's window is sent; the host never reads the cursor.

A placement is a JSON object; each key may be left out:

| Key | Value |
|---|---|
| `anchor` | `"window"` (the default) or `"cursor"`. |
| `at` | The point of the window, or of the surface on the mouse: `"top-left"` (the default), `"top"`, `"top-right"`, `"left"`, `"center"`, `"right"`, `"bottom-left"`, `"bottom"` or `"bottom-right"`. The same point of the surface is put on it. |
| `x`, `y` | Moves it by that many logical pixels. |
| `width`, `height` | Its size in logical pixels, at most `PC_MAX_OVERLAY_SIDE` (4096); 0 (the default) is the window's. |
| `input` | `"none"` (the default): clicks go through it to Phoenix. `"clicks"`: it takes the mouse but never the keyboard. `"keyboard"`: it takes the keyboard too, and has it from when it is shown until the user clicks elsewhere. |

A surface is kept inside Phoenix's window. One anchored to the mouse is not drawn while the mouse is not over the window. Only a surface that takes the keyboard ever takes the focus from Phoenix. No plugin's surface shows while a window of `protoncord.desktop`'s `show` or `ask`, or the host's question about a permission, is open.

A drawing is a JSON array of at most `PC_MAX_OVERLAY_COMMANDS` (2048) commands, at most `PC_MAX_OVERLAY_DRAWING` (256 KiB). Each is drawn over the ones before it, in the surface's logical pixels from its top left. Colours are `#rgb`, `#rrggbb` or `#rrggbbaa`. Each command is one of:

| Command | Keys |
|---|---|
| `{"rect": [x, y, w, h]}` | `radius`, `fill`, `stroke` and `width` (the stroke's, 1 by default). |
| `{"ellipse": [cx, cy, rx, ry]}` | `fill`, `stroke`, `width`. |
| `{"line": [x1, y1, x2, y2]}` | `stroke` (needed), `width`. |
| `{"text": "...", "box": [x, y, w, h]}` | `color` (`#dbdee1` by default), `size` (1 to 200, 14 by default), `weight` (100 to 950, 400 by default), `align` and `valign` (`"start"`, `"center"` or `"end"`), `wrap` (false by default), `font`: `"text"`, `"code"` or `"headings"`, Phoenix's own gg sans, gg sans mono and ABC Ginto. Text that does not fit its box ends in an ellipsis. At most `PC_MAX_OVERLAY_TEXT` (4000) bytes. |
| `{"image": id, "box": [x, y, w, h]}` | `source` (`[x, y, w, h]` of the image's pixels), `radius`. An image the plugin took back draws nothing. |

Any command may also have `opacity` (0 to 1) and `rotate` (degrees clockwise about the centre of its box). A key the host does not know, or a value out of range, refuses the whole drawing with `PC_INVALID_ARGUMENT`, and the log says why.

The events, each with JSON:

- `PC_OVERLAY_EVENT_CLICK` (1): a press of a button on a surface that takes clicks, `{"x", "y", "button"}`, the button `"left"`, `"right"` or `"middle"`.
- `PC_OVERLAY_EVENT_MOVE` (2): the mouse moved over it, `{"x", "y"}`, at most 30 a second. `PC_OVERLAY_EVENT_LEAVE` (3): it left, `{}`.
- `PC_OVERLAY_EVENT_WHEEL` (4): `{"x", "y", "delta"}`, 120 a notch, up positive.
- `PC_OVERLAY_EVENT_KEY` (5): a key pressed on a surface that takes the keyboard, `{"key", "ctrl", "shift", "alt"}`, keys named as in [`protoncord.shortcuts`](#protoncordshortcuts-v1-shortcuts-since-19). `PC_OVERLAY_EVENT_TEXT` (6): text typed there, `{"text"}`.
- `PC_OVERLAY_EVENT_BLUR` (7): it no longer has the keyboard, `{}`. The surface stays until the plugin hides it.

A click, key or text event counts as the user clicking something of the plugin's, so for five seconds after it the plugin may use the clipboard or type into the message box. Text is drawn with Direct2D and DirectWrite in the fonts Phoenix carries inside itself (see `docs/phoenix-internals.md`); where they cannot be found, Segoe UI.

It is a new table, not added to an older one, at interface index 39.

In Rust: `host.overlay()?` with `show(name, &Placement::window(Spot::BottomRight, 360.0, 96.0).offset(-12.0, -12.0).input(Input::Clicks))`, `draw(name, &drawing)` where `Drawing::new()` builds the commands (`rect`, `outline`, `ellipse`, `line`, `text(Text::new(...).size(15.0).weight(600))`, `image`, then `radius`, `opacity` or `rotate` on the last one), `hide`, `add_image`, `add_rgba`, `remove_image`, `set_handler(|event| ...)` with `OverlayEvent { kind, surface, json }` and its `point()`, `key()`, `held("ctrl")` and `delta()`, and `window()`. The kit's `gif` module reads a GIF's frames as RGBA for `add_rgba`, as Jumpscare and CursorBuddy do.

### `protoncord.shortcuts` v1 (`shortcuts`, since 1.9)

Keyboard shortcuts: a plugin names chords, such as Ctrl+Shift+K, and is told when one is pressed in Phoenix's windows. It is never told of any other key.

- `set(json)` replaces the plugin's shortcuts with the JSON array `[{"id", "keys", "title"}]`, at most `PC_MAX_SHORTCUTS` (16) and `PC_MAX_SHORTCUTS_JSON` (16 KiB). `id` is 1 to 64 printable characters, `title` one line of 1 to 100 that says what it does, and `keys` the chord: `Ctrl`, `Alt` and `Shift` (any of them, in any order, joined by `+`), then one key. A chord needs Ctrl or Alt, unless its key is F1 to F24. `[]` removes them. Each is listed on the plugin's page under **Shortcuts**.
- `set_handler(handler, user)` sets, or with `NULL` removes, the handler: `(user, PC_SHORTCUT_PRESSED, id, json)` on a host thread of the plugin's own, `json` being `{"keys", "channel"}`, the chord as the host writes it and the channel open in Phoenix's main view as a string: `"0"` before one is open, and always for a plugin without `account: conversations`. A press counts as the user clicking something of the plugin's, so for five seconds after it the plugin may use the clipboard or type into the message box. After a press, `PC_SHORTCUT_RELEASED` (2) comes with the same `id` and JSON once the chord's Ctrl or Alt is let go, as Alt+Tab ends when Alt is: letting go of Shift is not a release, and a chord of F1 to F24 alone is never released.

The keys are the letters, the digits, F1 to F24, `Tab`, `Enter`, `Escape`, `Space`, `Backspace`, `Insert`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, `Left`, `Up`, `Right`, `Down`, and `;` `=` `,` `-` `.` `/` `` ` `` `[` `\` `]` `'` where a US keyboard has them.

A chord a plugin has is taken from Phoenix: Phoenix never sees that key press, so a chord that is also one of Phoenix's own shortcuts does the plugin's thing in its place while the plugin runs. The host reserves Ctrl+R for restarting Discord. A chord with Alt matches only with the left Alt: right Alt is AltGr on many keyboards, which Windows sends as Ctrl+Alt, so AltGr+Q still types "@" on a German keyboard and is never a plugin's Ctrl+Alt+Q. Ctrl+R, a chord another plugin has, and the chords Windows and text editing need (Ctrl+A, C, V, X, Y, Z, Backspace, Delete and Escape, Ctrl+Shift+Z and Escape, Alt+F4, Tab, Space and Escape, Ctrl+Alt+Delete), are `PC_CONFLICT`, and none of the list is taken. A held chord is told once.

The host watches the keys Phoenix's UI thread takes from its queue, as for key sounds, so a chord works while Phoenix's window, or one of its own, has the keyboard; not while another program has it, and not on a plugin's surface that takes the keyboard, which is told of every key itself. Both functions need `discord: interface`.

It is a new table at interface index 42.

In Rust: `host.shortcuts()?` with `set(&[Shortcut { id: "open", keys: "Ctrl+Shift+P", title: "Open the palette" }])`, `clear()`, and `set_handler(|pressed| ...)` with `Pressed { kind, id, json }`, its `released()` and `channel()`. The kit's `palette` module draws a searchable list on a surface and takes its keys, as CommandPalette's.

### `protoncord.composer` v1 (`composer`, since 1.9)

The text field that has the keyboard in Phoenix's window, such as the message box or the editor of a message, for a plugin that helps the user type in it: what it holds, keys the plugin takes while it has the keyboard, and edits made as typing makes them. TabComplete uses it to indent code blocks and complete code.

- `set_handler(handler, user)` (`messages: rewrite`) sets, or with `NULL` removes, the handler, called on a host thread of the plugin's own with `(user, kind, key, state)`. `PC_COMPOSER_CHANGED` (1) comes when the field's text or caret changes, or a field gets or loses the keyboard; `PC_COMPOSER_KEY` (2) when one of the plugin's keys is pressed in it, with the key as the plugin named it.
- `set_keys(json)` (`discord: interface`) replaces the keys the plugin takes, a JSON array of at most `PC_MAX_COMPOSER_KEYS` (16), such as `["Tab", "Shift+Tab", "Enter", "Ctrl+Space"]`: a key named as for [`protoncord.shortcuts`](#protoncordshortcuts-v1-shortcuts-since-19), with any of `Ctrl+`, `Alt+` and `Shift+` before it, and unlike a shortcut it needs none. While a text field has the keyboard, such a key is not given to Phoenix and the plugin is told of it instead, with the field as Phoenix left it after everything before the key. Ctrl+A, C, V, X, Y, Z and R, Alt+F4, Tab, Space and Escape, Ctrl+Alt+Delete, and a key another plugin takes are refused (`PC_INVALID_ARGUMENT` and `PC_CONFLICT`). `[]` gives them back. Take keys only where the plugin acts on them, such as inside a code block, and give one back with a `press` edit when it turns out not to.
- `edit(json)` (`messages: rewrite`) changes the text as typing would, and returns once the field shows the change. `{"version", "start", "end", "text", "caret"}` replaces `start..end` with `text` and puts the caret at `caret` in the text after it, and an optional `"select"` leaves that many code units after the caret selected, so what is typed next replaces them, as an argument filled in for the user; `text` may hold new lines (typed as Shift+Enter) and no other control characters. `{"version", "press": key}` gives Phoenix a key the plugin took after all: Enter outside a code block still sends. It works only within five seconds of one of the plugin's keys or a click on something of the plugin's (`PC_DENIED` otherwise), and only on the field as it was at `version` (`PC_CONFLICT` once the text changed since). `PC_NOT_FOUND` when no field has the keyboard, `PC_ERROR` when the field did not end as asked, such as when the user typed meanwhile. At most `PC_MAX_COMPOSER_EDIT` (16 KiB) of JSON.
- `read(sink)` (`messages: rewrite`) writes the state now.

The state is JSON: `{"version", "focused": true, "text", "start", "end", "box": {"x", "y", "width", "height"}}`, or `{"version", "focused": false}` when no text field has the keyboard. Offsets count UTF-16 code units, as Windows does, and `start..end` is the selection, equal when it is only the caret. `box` is where the field is, in Phoenix's window's logical pixels, as overlay surfaces are placed, so a list can be shown over it; there is no caret position. `version` goes up with every change. A field of more than `PC_MAX_COMPOSER_TEXT` (16 KiB) of text, and every field in a conversation Secure Messaging protects, is reported as not having the keyboard.

How it works: Phoenix describes its interface to screen readers through Windows UI Automation, and the host asks it for the focused text field after each key or click Phoenix takes, and twice a second while nothing happens, only while a plugin listens. When Windows says something else has the keyboard, as it does for a Phoenix on another desktop, the host looks in Phoenix's window for the field Phoenix says has it, but only just after a key or click Phoenix took. Phoenix's text fields cannot be changed through UI Automation, so an edit is a series of keys the host posts to Phoenix, as a keyboard would send them: arrows to move the caret, Shift with them to select, the characters to type over the selection, Backspace to remove it. The host holds Shift as each key needs and nothing else, so what the user holds does not get in the way, and puts back what they hold afterwards. The caret moves a character at a time, so an edit far from the caret in a long text takes a moment.

It is a new table at interface index 43.

In Rust: `host.composer()?` with `set_keys(&["Tab", "Enter"])`, `set_handler(|event| ...)` with `ComposerEvent { kind, key, json }`, `edit(&ComposerEdit { version, start, end, text, caret, select })`, `press(version, "Enter")` and `read()`.

## Options in Rust

Most plugins' settings are a few switches and lines of text. `protoncord_phoenix_api::options` keeps them in the plugin's storage and shows them on its page, so a plugin declares them once:

```rust
const OPTIONS: &[Opt] = &[
    Opt::section("Signature", ""),
    Opt::switch("on", "Sign messages", "", true),
    Opt::field("name", "Signature", "The line after your message", "a chronic discord user"),
    Opt::slider("chance", "Messages signed", (0.0, 100.0, 5.0), "%", "100"),
    Opt::choice("where", "Put it", "", &["Under the message", "On the same line"], "Under the message"),
    Opt::list("not", "Never in", CHATS | CHANNELS | SERVERS, "Never Sign Here"),
];
let options = Options::load(host, OPTIONS)?; // in `new`
options.publish("Signature", "Ends each message you send with a line of your own.")?; // in `start`
// In the settings handler:
options.handle(id, value)?;
```

Every piece of text on a page has to earn its place. A row is a title and its control: leave its second line empty unless it says what the row cannot show, such as what happens later or elsewhere, a sample of the result, or what is wrong. What goes in a field is its hint (`Opt::field`), shown only while it is empty. A number's range is held as it is typed (`Opt::number`): one past an end becomes that end, what is no number leaves the one before, and an emptied field is the default again. A plugin with nothing to set publishes its page without rows, and the page opens on its permissions or on what it is.

What can be set by hand should not be typed: use `Opt::slider` for a number whose feel matters more than its digits, `Opt::colour` for a colour, `Opt::font` for a font, `Opt::people` and `Opt::list` for who or what is picked by name (with an item for their menus), and `Opt::table` for entries the user writes. `number(id)`, `ids(id)` and `rows(id)` read them. Two ways to do a thing are a choice of two, not a switch that says "not the other"; and what another option makes pointless is left out with `Opt::only(id, is)`, which shows the options after it only while the option `id` is that choice, or `on` or `off`.

`on(id)` and `text(id)` read the values. A text option is a text field on the page (`PC_SETTINGS_ITEM_INPUT`): `handle` reads what was typed when the user leaves it, so it needs nothing beyond `settings` and `storage`. A choice is a dropdown of its names (`PC_SETTINGS_ITEM_CHOICE`), for anything that is one of a known few: `text(id)` gives the name chosen, and a stored value that is none of them reads as the default. Use a choice rather than a text option the user must spell right. `set_extra(rows)` adds the plugin's own rows after the options, and `set_rows(lead, extra)` puts some before them too; a `Row::Choice` is a dropdown of the plugin's own names (2 to 250, up to 60 characters each), whose handler is given the number picked, and a `Row::Field` a text field with a hint, or a search bar. `row.tagged("Running")` puts a tag on a line of text or a switch, and `row.under()` folds a row away under the one above it. `set_switch(id, on)` and `set_text(id, text)` change a switch or a text option from the plugin's own code (such as its composer button or a preset), and `set_notice(text)` shows what went wrong at the foot of the page until it is cleared. Values live in the storage namespace `options`, keyed by ID.

## Lifecycle guidance

Do no work in `DllMain`. Create resources in `init`, begin work in `start`, and make `stop` idempotent. Never leave plugin-created OS threads running after `stop` returns; prefer `protoncord.tasks` so the host can cancel and drain work automatically on hot swap.

The host watches the plugins folder. Adding, removing, or replacing a plugin's files, or flipping its switch in settings, loads, unloads, or reloads it within about half a second, and the Plugins page updates on its own. Each plugin's process loads a private copy of its DLLs, so you can build straight into its folder while it runs. Every Phoenix hook an interface needs is installed at startup and passes through until a plugin uses it, so no plugin needs a restart to turn on. The themes folder is watched the same way.
