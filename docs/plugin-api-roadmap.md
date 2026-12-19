# Plugin API roadmap

Where the plugin API is going, so that any plugin, Secure Messaging first, can be built as a plugin rather than as part of the host. It is drawn from an audit of every plugin in the old Electron ProtonnCord (400) and Vencord's most used ones. `docs/plugin-api.md` describes what exists today.

## Shape

- The ABI 1.x core stays as it is: the descriptor, `init`/`start`/`stop`/`destroy`, and the host table with `log`, `data_dir` and `get_interface`.
- Everything else is an **interface**: a size-tagged, independently versioned table a plugin looks up by name with `get_interface("protoncord.<area>", minimum_version)`, under a capability its manifest declares. A newer version only appends fields. An interface whose place Phoenix's current build lacks is still handed out, so a plugin keeps running with the rest: its registrations are kept and answer `PC_OK` but do nothing, and what needs the missing place answers `PC_UNSUPPORTED`. `protoncord.features` says which interfaces are live and why not. Only interfaces still on this roadmap, and the window border, return `PC_UNSUPPORTED` from the lookup itself.
- Plugins run sandboxed, one process each, and reach the PC only through interfaces, each gated by a capability and narrowed by the manifest's `permissions`, which the user approves. A new interface that reaches outside Discord says what a user is agreeing to and gets its own permission entry.
- Shared types: `pc_id` (a Discord snowflake), `pc_handle` (an opaque, owner-scoped host handle), `pc_op` (an asynchronous operation with exactly one completion), UTF-8 and byte spans, and versioned, size-prefixed records for everything else. Inputs are borrowed for the duration of a call; anything kept must be copied or retained. Each side frees only what it allocated.

## Threads

Every callback documents the thread it runs on:

- **UI**: GPUI's foreground thread. Rendering, input and UI actions. Never blocks.
- **Events**: one ordered lane per Discord account, for gateway events, message intake and send preparation.
- **Worker**: a cancellable pool for I/O, crypto, decoding and network calls.
- **Transport**: the final, inline allow-or-deny check on outgoing requests. Plugins never run here; the host checks permits plugins prepared earlier.

The host marshals calls to the right thread and delivers completions on the lane a plugin asks for. Nothing waits on another lane while holding Phoenix's locks.

## Hot unload

Every registration (hook, subscription, UI slot, timer, operation) belongs to the plugin instance that made it. Replacing or unloading a plugin: stop admitting new calls, revoke its registrations and views, cancel and drain its work, then `stop`, `destroy` and end the plugin's process. A plugin that cannot drain has its process ended and shows as faulted. Protection policies a plugin claimed, such as Secure Messaging's "never send plaintext here", are held by the host and stay in force while the plugin reloads or is missing.

## Interfaces

Priority **P0** is what Secure Messaging needs; **P1** covers the most-used plugins; **P2** native surfaces; **P3** specialist features.

| Interface | Provides | Priority |
|---|---|---|
| `protoncord.features` | Which interfaces and Phoenix sites work on this build, and why not. | P0 |
| `protoncord.tasks` | Run work on a lane, timers, cancellation. | P0 |
| `protoncord.storage` | Atomic, namespaced key-value transactions per account; plugin files. | P0 |
| `protoncord.secrets` | DPAPI, FIDO2 and OneKey custody operations, with cancellable prompts. | P0 |
| `protoncord.session` | Current account, readiness, account switch and logout, selected channel per window. | P0 |
| `protoncord.channels` | Servers with their roles, owner, counts and details, every server held, a member's roles and permissions, and which server a channel is in, from what Discord already sent (live, v1). Next: a server's channels and their overwrites, revisions. | P0 |
| `protoncord.messages` | Message lookup, history pages, ordered intake with checkpoints and acknowledgement. | P0 |
| `protoncord.send` | Send and edit hooks that pass or replace the JSON body (live, v1). Next: cancel, defer, messages with files, and programmatic send, edit, reply and delete with receipts. | P0 |
| `protoncord.policy` | Host-held protection policies enforced at the request serializer and the HTTP transport, independently. | P0 |
| `protoncord.uploads` | A hook given each file of a message as it is sent, to rename it or replace its contents (live, v1). Next: streaming large files, and authenticated attachment download. | P0 |
| `protoncord.render` | Message content projections: replace, decorate or hide what a message shows, everywhere it is shown. Text, styled spans of it (a colour, a background, bold, italic, underline, strikethrough), small lines under a message, hiding, and leaving out its media or stickers are live (v1). Small inline elements in text, such as images beside mentions, are not. | P0 |
| `protoncord.header` | The author line above messages: the name, its colour, tags after it and the time, told the author's server roles and permissions (live, v1). Next: the compact layout, coloured tags and icons. | P1 |
| `protoncord.ui` | Native widget builder, settings pages, message accessories, composer and header buttons, dialogs, toasts. | P0 |
| `protoncord.events` | Typed subscriptions: messages, typing, presence, relationships, group DM members, voice, calls, read state; `READY`; names of users, conversations and servers; notifications; rules that silence users, ping once per DM or keep calls from ringing in Phoenix's own notifications (live, v1). Next: reactions, server members, and the title and text of Phoenix's own notifications. | P1 |
| `protoncord.users` | Users, profiles, relationships, presence, notes. | P1 |
| `protoncord.menus` | Items on the menus of messages, users, channels, servers and roles, and for the image or link a message's menu was opened on, with Phoenix's icons, told what they were clicked on (live, v1). A message's stickers and attachments, with items shown only on messages that have one, the server emoji its menu was opened on, and a role's name and colour. Next: the selected text. | P1 |
| `protoncord.commands` | Local slash commands in Phoenix's slash-command list, with string and integer options; a command sends text as the user, shows a notice or does nothing (live, v1). Next: the conversation it was sent in, choices and autocomplete for options, more option types. Keyboard shortcuts are `protoncord.shortcuts`. | P1 |
| `protoncord.settings` (v2) | Typed settings schemas, validation, migration, change notification. | P1 |
| `protoncord.net` | Outgoing HTTPS to the hosts a plugin was approved for (live, v1). Next: WebSockets, streaming answers, quotas. | P1 |
| `protoncord.desktop` | Clipboard text, dialogs, Save, approved file reads, opening web links (live, v1). Next: file pickers, notifications, window state. | P1 |
| `protoncord.devices` | Security keys (WebAuthn assertions) and approved WinUSB devices (live, v1). | P1 |
| `protoncord.requests` | Empty or stop requests Phoenix sends to Discord's API by route; stop performance metrics (live, v1). Next: header and query changes. | P1 |
| `protoncord.client` | Named client tweaks a plugin switches on, such as F1 not opening help, the window title, the volume of notification sounds, and Shift's buttons and more quick reactions on the message hover bar (live, v1). | P1 |
| `protoncord.expressions` | Rules for how Phoenix offers emojis, stickers and GIFs: server emojis left out of the emoji autocomplete, picked GIFs and stickers put in the message box instead of sent, reacting to a message as the user, favourite emojis first in the autocomplete, and reading the account's favourites and a server's own emojis and stickers (live, v1). Next: the emoji picker's search, quick reactions. | P2 |
| `protoncord.chat` | Acting on the messages in chat as the user: editing a message's text or its embed flag, moving chat to a message or to either end of the channel open, and reading a channel's history or searching it (live, v1). Next: moving Phoenix's window to another channel (it stays on the one it shows; KeyboardNavigation and RecentDMSwitcher wait on it), a button on the message hover bar, and styled text spans. | P2 |
| `protoncord.actions` | Post and pin messages as the user, the members of a conversation or server with their roles, friend invites, and what Spotify is playing (live, v1). Next: delete. `protoncord.chat` edits. | P1 |
| `protoncord.account` | What a plugin may read about the signed-in account itself: the devices signed in to it (live, v1). Next: what Phoenix timed while starting. Nothing in it signs a device out. | P2 |
| `protoncord.services` | Versioned services and topics between plugins. | P1 |
| `protoncord.theme` | Read the themes, choose one by name, and lay colours, saturation, panels and fonts over the active theme (live, v1). Next: surface styles and assets. | P2 |
| `protoncord.navigation` | The channel open in the main view and each change, and the channel Phoenix starts in (live, v1). Next: opening a channel in the running window; server, channel, DM and member list decorations, ordering and badges. | P2 |
| `protoncord.lists` | A server's channels shown under other names in its channel list (live, v1). Next: the server list: hiding servers, and folders. | P2 |
| `protoncord.overlay` | Surfaces a plugin draws on over Phoenix's window, placed against the window or the mouse, with rectangles, lines, images and text in Phoenix's fonts, that let clicks through or take clicks or keys (live, v1). Next: a surface anchored to a part of Phoenix, such as a message or a link, and animation the host runs. | P2 |
| `protoncord.shortcuts` | Chords a plugin is told of when pressed in Phoenix's windows, taken from Phoenix, listed on its page, and told when the chord's Ctrl or Alt is let go (live, v1). Next: letting the user choose the chord. | P2 |
| `protoncord.profiles` | The profiles Phoenix receives: lines under the bio and theme colours (live, v1). Next: banners, avatars and decorations from other services, badges, and sections of their own. | P2 |
| `protoncord.audio` | Phoenix's sounds played from a plugin's files or as another of Phoenix's sounds, and the Open dialog for a sound file (live, v1). Sounds played on demand are `protoncord.sound`. | P2 |
| `protoncord.member_list` | A server member list's rows: the name, its colour, tags after it and the line under it, told each member's roles, presence and timeout (live, v1). Next: headings, icons and banners. | P2 |
| `protoncord.media` | Media viewers, voice and screenshare controls. | P2 |
| `protoncord.sound` | Short WAV and MP3 clips played through Phoenix at a volume, alongside each other, and clips the host plays for keys pressed in Phoenix's window without telling the plugin of keys (live, v1). Next: the system's media session, what a player is playing and control of it. | P2 |
| `protoncord.presence` | The activities the account sends: add, change or hide them before they go, and send them again (live, v1). Next: what others see of the account, and local providers such as games and media players. | P3 |
| `protoncord.capture` | Recording, export and companion process bridges. | P3 |

Each interface is built on a Phoenix site the host finds itself (see `native/host/src/settings/locate.rs` for the approach), cached per build, and covered by an offline locator test and, where it affects what users see, an end-to-end test.

## Secure Messaging's needs

- **Fail closed.** The host loads a readable index of protected conversations before any DM send is admitted, and enforces it at two independent points: the request serializer and the HTTP transport. A protected send leaves only with a one-time permit bound to the account, channel, operation and exact encrypted body. If Secure Messaging is not loaded, has faulted, or a gate cannot be installed on this build, sends and uploads in protected conversations are blocked; if the protected list cannot be read, all DM sends are.
- **Every send path.** New messages, edits, replies, forwards, retries, scheduled sends, programmatic posts, drafts and draft sync, stickers, voice messages and attachments.
- **Ordered, exactly-once intake** from live events, history and backfill, with checkpoints the plugin acknowledges after its own durable commit, so ratchets advance once however often a message is shown.
- **Membership and account changes** revoke stale permits, uploads and projections; ambiguous membership keeps a conversation blocked.
- **Projections**: plaintext, verification state and lock state shown in the timeline, replies, search, notifications and accessibility text, never sent to telemetry, previews or draft sync.
- **Encrypted attachments**: streamed encryption into Phoenix's upload path, both reservation and transfer gated; authenticated download and decryption for viewing or saving.
