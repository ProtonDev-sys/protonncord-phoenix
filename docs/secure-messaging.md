# Secure Messaging in Phoenix

The workspace plugin requires messaging interface v2. The composer callback seals text locally using the sender and channel supplied for that send. History, rosters, key announcements and encrypted files use the host's Discord session (below).

## Host session

Phoenix's host recognises the signed-in session in Phoenix's own REST client: every Discord request passes the REST builder, whose client argument leads to the account token. The host finds the token by content (three base64 segments whose first decodes to a Discord user ID), so the account ID comes from the token itself. The search runs on its own thread, never on Phoenix's request thread. The token stays in memory, is erased when replaced, is never logged or written anywhere, and is sent only to `discord.com` over TLS with Phoenix's user agent and super properties when those are found. `cargo xtask smoke` checks that the session is recognised.

Plugins with the `messaging` capability reach only DMs and group DMs through it: the channel object and members, history pages of 50, posts that must be a canonical PCEM envelope or PCEK1 announcement, and encrypted uploads. Until Phoenix has made a request, those calls report that they are waiting for sign-in.

Phoenix and the Electron ProtonnCord client can exchange PCEM text in Discord DMs and group DMs. Enable Secure Messaging in the conversation, exchange key announcements, and compare fingerprints with the other participants through a separate trusted channel. Phoenix keeps the send gate active while keys or participant selections need review.

## Wire format

- `PCEK1:` announces the Discord account's Ed25519 signing key and X25519 encryption key. The account signs the canonical announcement, and the receiver checks the signature against the Discord author. The fingerprint covers a protocol domain separator, the Discord user ID, and both public keys. The display uses sixteen groups of four uppercase hexadecimal digits.
- `PCEM3:` encrypts the message as an AES-256-GCM body under a fresh content key and nonce. It wraps the content key separately for each selected recipient and the sender using RFC 9180 base-mode HPKE with X25519, HKDF-SHA256, and AES-128-GCM. Ed25519 signs the envelope, including its recipient list, counter, and mention metadata. The authenticated header binds the Discord author and channel even though the compact wire omits them.
- Phoenix also opens `PCEM1:` and `PCEM2:` using the original headers and signature inputs. Canonical checks enforce JSON ordering, object shape, safe integers, and unpadded base64url. Phoenix additionally enforces the original field order in the `PCEK1:` and `PCEM1:` objects. The Electron serializer already emits those orders.

Discord sees the public key announcements, recipient IDs, selected user mentions, message timestamps, and approximate message lengths. PCEM uses long-lived keys. A captured envelope can be opened later by someone who obtains the corresponding recipient private key.

## Identity and import

Phoenix generates an identity from OS randomness unless you choose OneKey or import. Each signed-in Discord account gets a separate Phoenix vault at `%APPDATA%\ProtonnCord\data\protonncord.secure-messaging\pcem\<Discord user ID>\state.bin`. A file lock coordinates Phoenix writers. State is sealed with Windows user DPAPI and account-specific entropy, written through a temporary file, and atomically replaced. Windows refuses DPAPI to a sandboxed plugin, so the host seals and opens for it (`desktop.protect` and `desktop.unprotect`, the **Windows encryption** permission); the same goes for the old client's keys on import.

**OneKey setup** uses the old client's OneKey Classic WinUSB `CipherKeyValue` exchange with the same deterministic profile input. Phoenix derives the old hardware-vault key, then derives the account-specific signing and encryption keys from it. The same device and Discord account produce the same fingerprint. OneKey is required for derivation. Phoenix seals the resulting identity with DPAPI for normal use. Changing the local identity keeps the previous key for eligible history and requires re-enabling protected conversations.

**Import old vault** reads `%APPDATA%\ProtonnCord\secure-messaging\vault.bin` and its quarantine journal if present. It also recognizes the old client's user-data overrides. For Electron `v10` files, it reads the DPAPI-wrapped key from a matching Discord user-data `Local State` and uses authenticated decryption to identify the right installation. It also supports direct DPAPI safeStorage files. Neither source directory nor `Local State` is modified. Import asks for the associated OneKey or a Windows WebAuthn assertion when the old vault has a hardware layer. The old PRF and large-blob formats are read with their original vault-key derivation and authentication.

Import chooses the signed-in account's old identity, trusted peers, key history, conversation settings, and replay records. It retains compatible Phoenix records within the same storage limits, keeps the earlier Phoenix local identity for history, and flags conversations with conflicting peer decisions for review. Existing host protection stays active. Secure Messaging data and key material stay out of logs. Imports and OneKey setup run on the host's worker lane.

## Trust, sending and receiving

Use the lock button in a DM or group DM composer bar to turn on Secure Messaging and share your signed key announcement. The lock is not shown in a server's channels, which cannot be encrypted. Peers running either client can do the same. Your local fingerprint is shown in Settings → Plugins → Secure Messaging, and each peer's fingerprint appears in the conversation's lock menu with a **Verify** button. A Verify button approves only the fingerprint it was drawn with (its ID carries the first 32 characters): if a newer announcement from that peer arrives before the click, the click is refused rather than trusting a key the menu never showed. In a group, enabling defaults to verified participants (or all current participants if none are verified yet) and preserves an existing selection for the same membership; excluded participants can be re-included from the lock menu.

Phoenix requires explicit fingerprint approval on first use. A new signed key announcement from a previously trusted peer blocks conversations selecting that peer. A same-key re-announcement leaves the earlier publication timestamp intact, so it cannot conceal an intervening replacement. Phoenix can approve a replacement fingerprint directly and retains the retiring key for eligible history. Re-enable the conversation to pin the new selection. The old client uses separate forget and trust steps. Phoenix checks live group membership before sending and keeps protection active during review.

Phoenix writes the outgoing counter before releasing ciphertext to the host. For an imported or OneKey-derived identity, Phoenix advances the counter to a clock-based floor when needed to reduce collisions with an independent old-client counter. A shared identity has independent stores across both clients. Use one sender at a time for that identity if the two clients might generate overlapping counters.

Phoenix authenticates incoming messages against the sender, conversation and trusted keys. The history worker checks the latest 50 records of the conversation whose lock menu was opened and up to three conversations needing review. It keeps up to 4,096 replay records per account. A verified message can be fetched again. A copy under another message ID, a reused counter or envelope ID, or an older version of a verified edit is rejected.

Phoenix uses two display paths.

- The **markdown hook** sees the envelope without a reliable author or message ID. It shows “🔒 Encrypted message” for well-formed encrypted text and a short label for a key announcement. This keeps plaintext out of reply previews, notifications and forwarded snapshots. Invalid wire text stays readable.
- The **row projection** checks the signed-in account, conversation, message ID, author and known replay records before displaying text or files. A copy that can be opened only under another identity or in another conversation gets a warning. The host discards cached rows and file URLs on account switches and when trust changes. If row projection is unavailable, the message stays encrypted.

The lock in a DM or group DM opens Secure Messaging for that conversation, a dialog over it: the **Encrypt** switch (with the reason when sending is blocked), everyone in the conversation under **Recipients** with the fingerprint of the key each is known by, and your own fingerprint under **Your key** with **Share** to post your key again. A recipient whose key is new has **Verify** beside the fingerprint to compare; in a group each verified recipient has a switch for whether messages are encrypted to them. Four recipients are listed at a time. It is in the middle of the window, which is dimmed behind it and takes no clicks while it is open; in a small window its rows scroll. **Close** closes it, and so does a click outside it.

## Attachments and limits

Phoenix refuses outgoing PCEM text that would exceed Discord's 2,000-character limit. Shorten the message or select fewer recipients. Stickers, rich embeds and polls stay blocked in protected DMs. A forward is sent as an encrypted copy (see Forwarding).

Attach files in a protected conversation as anywhere else: with the **+** button, drag-and-drop or paste. They appear in Phoenix's composer as usual, and send with the message's text when you press Enter. Phoenix uploads a draft as soon as it is added, so in a protected conversation the host keeps that upload on the computer:

- The draft's upload reservation goes to Discord with its file name replaced by random characters of the same length. Discord learns its size, its type, its extension and the length of its name, when it is added rather than when the message is sent.
- The upload URL in Discord's answer is replaced with one on the host's loopback server (`127.0.0.1`, token-gated), so Phoenix's upload of the file lands there and is kept in memory.
- When the message is sent, the body gate passes its text and those files to Secure Messaging, which seals them as one PCAF bundle (up to 10 files, 500 MiB in total, and your account's Discord upload limit) with the text as its caption, and wraps the `PCEA2` descriptor in PCEM3 for the selected recipients. The host uploads the ciphertext to Discord's upload bucket without credentials and rewrites the message to carry the envelope and the opaque `pc-<id>-<n>.pcaf` attachments in place of the drafts. A message with attachments is let through only with exactly the encrypted names that send authorized.

If any step fails, the message's text is removed and Discord refuses it, so nothing unencrypted is sent. A message whose files did not go through the loopback server (their reservation was not seen as one for a protected conversation) is refused whole: its body is blanked before it leaves. The draft upload fails closed too: a reservation is not sent when more than 32 files are already awaiting Discord's answer, and when the loopback server cannot take a draft, the upload URL in Discord's answer is emptied, so the upload fails instead of sending the file to Discord. One gap remains: if the host never sees Discord's answer to a reservation it disguised, Phoenix uploads that draft to Discord's bucket unencrypted (under the random name, attached to no message). The host logs an error when an answer is 30 seconds overdue.

For received PCEM attachment messages, Phoenix authenticates and decrypts the bundle in memory, serves the decrypted bytes only over an authenticated loopback URL (`127.0.0.1`) that is zeroized on eviction or unload, and projects the real attachment metadata (images, videos, audio, and files) directly into Phoenix's native message renderer. Clicking a decrypted image or video opens it in Phoenix's own media viewer, as for any other message.

Each decrypted file URL contains its own random 256-bit token. A token authorizes only that registration and expires when the file is replaced, evicted or revoked. Draft uploads use separate tokens. Every answer has a `Content-Security-Policy` that sandboxes it and allows no scripts, `X-Content-Type-Options: nosniff` and `Cross-Origin-Resource-Policy: same-origin`; only images (not SVG), video and audio are served `inline`, and everything else as a download, so a decrypted file opened in a browser cannot run script against the server. Request lines and headers are limited to 8 KiB each, 64 headers a request and 128 connections at once.

Links remain in the decrypted text. ProtonnCord does not submit them to Discord for automatic link previews. Opening a link still contacts its destination.

A message whose text travels as a detached `message.txt` shows its first 48 KiB in chat; the reader saves the whole file.

Every request into a protected conversation is checked where Phoenix serializes its body, before the request is built. The text of a new message is replaced with PCEM there, where the request's route names the conversation: Phoenix's message does not say which conversation it is for (0.1.0.2208 kept the channel in it, 0.1.0.2498 does not; a gate that read it there sealed nothing on 2498, and every message was refused). A message with files is sealed whole before that, by the body gate. What then leaves must be a canonical wire payload authorized for that conversation on the body path, and any body with a field a message can carry (text, embeds, a poll, components, stickers, attachments) is checked, so a message without text is refused like one with plaintext. A body that cannot be found or read there is not let go: the request's route is overwritten, so it reaches nothing. The transport gate, in the request builder, searches a built request for its body only when that check could not run (its hook is missing); a request that was checked there is left alone. Until 2026-12-06 it searched every request into a protected conversation, and on 0.1.0.2498 the search of a history load, which has no body, came upon another request's JSON (a read-state update) and blanked it.

Until 2026-12-05 the transport gate was the only check of the final body, and it searched the built request for it. The search gave up after 4,096 blocks of memory, walked depth first, so on a busy client it often found no body at all and let the request go as one without a body. A draft's upload reservation then went to Discord as it was, its file was uploaded there in plain, and the message was sent with the plain file and plain text. Text alone was not affected: the body gate had already replaced it. Phoenix's host keeps the protected conversation list independently of the plugin, so protection survives reloads and unavailable keys. Explicit user mentions from the selected recipients are carried in authenticated PCEM3 metadata. Phoenix relies on Discord's handling of the wire mentions for notifications. Only message creation, message edits and upload reservations are gated: reactions, typing, pins and other routes carry no message text.

## Editing

Edit your own encrypted messages as any other: the Up arrow, or **Edit** in the message's menu. In a protected conversation the editor opens with the message's text, not its envelope, and saving seals the new text as a new envelope for that message, to the conversation's current recipients. The rules are the old client's, so both clients accept and refuse the same edits:

- Only your own messages, and only those this client can authenticate. Messages sent from ProtonnCord Mobile and long messages with detached text cannot be edited; their editor is left holding the envelope, and saving it unchanged is refused.
- Files and stickers of the message are kept; only its text changes. A message of files alone opens with an empty editor, and a message of text alone cannot be saved empty.
- Each edit uses a new counter, which readers require to be higher than the one they saw, so an edit cannot be rolled back to an earlier version. Saving unchanged text also seals a new envelope.

The edit gate asks the plugin for the envelope before the request body is written, and authorizes exactly that envelope for that message at the transport gate. An edit the plugin refuses has its text emptied and Discord rejects it; the reason shows in the lock menu. An envelope typed or pasted into the editor by hand was sealed for no edit and is refused. If protection is off in the conversation, the editor shows the raw envelope and nothing is sealed.

`cargo xtask live-edit` checks this against the @Protonn DM with the test plugin: it posts an envelope, opens the editor, reads the plaintext off the screen, saves an edit and decrypts the server's copy. Two modes check that the test itself can fail: `PROTONCORD_LIVE_EDIT=no-open` leaves out the hook that puts the plaintext in the editor, and the run must report that the editor held the envelope; `no-editor` registers no editor, and the edit must be refused and the message stay as it was. It has not been run against the real plugin with a real identity; that path has unit tests only.

## Forwarding

Forward a message into a protected conversation as into any other: **Forward** in its menu, then pick the conversation. Discord's own forward would keep a readable snapshot of the message, so it is never sent. When Phoenix serializes the forward's request the host fetches the forwarded message from Discord, Secure Messaging makes a copy of it, and a new encrypted message goes out in the forward's place, written the way the old client writes one, so both clients show it alike:

- The copy's text is `**Forwarded copy from <author>** • <t:seconds:f>`, a blank line, and the message's text. Mentions are written out as names (`@name`, or `@user-1234` when Discord's copy of the message does not name the user), so the copy pings no one. Links and text of the message's embeds follow the text.
- An encrypted message is opened first, as what its author wrote where it was posted; its files are downloaded, authenticated, and sealed again for the destination's recipients. A plain message's files are downloaded from Discord's CDN and sealed (up to 10 files, 500 MiB in total).
- A note typed in the forward dialog is sent by Phoenix as a message of its own, and is encrypted like any other.
- The forward is refused, with the reason in the lock menu, when the conversation needs review or its keys are not ready, when the message has nothing to copy (a sticker alone), when the copy's text does not fit in an envelope, or when it is a forward of a forward whose copy is itself an envelope: that copy has no author or place to authenticate it against, so forward the message from the conversation it was written in.

Differences from the old client: stickers of the message are not forwarded; role and channel mentions are always written as `@role-1234` and `#channel-1234`, as the host does not give the plugin their names; a long text is not sent as a detached `message.txt`; and forwarding a message out of a protected conversation into an unprotected one is not blocked: Discord's forward then carries the envelope, which stays unreadable there.

`cargo xtask live-forward` checks this in the @Protonn DM with the test plugin: it sends a line and a text file there, forwards each to the same DM from Phoenix's forward dialog, and reads Discord's copies back: each must be a new envelope holding a forwarded copy, the file sealed again, with no snapshot of Discord's. `cargo xtask live-attach` does the same for a line, a text file and an image sent from the composer. Both run a Phoenix that ends itself before a message for any other conversation can leave. Neither has been run against the real plugin with a real identity; that path has unit tests only.

## Known limitations

- A native row has no edit timestamp. Display uses the edit time of a matching verified record when available. Outside the replay window or before history verification, a row can establish its author and conversation but cannot prove that it is the first copy or determine the exact time of an edit.
- Rebuilding a row leaves its decrypted message object in Phoenix memory until exit. The host cannot safely release Phoenix's own reference counts. This applies to text-only rows too. Decrypted file bytes use a separate cache of up to 64 files with a 64 MiB target, allowing a single larger file. They are zeroized when the last reference is dropped.
- A draft's file still reaches Discord unencrypted if the host never sees Discord's answer to its disguised reservation (see Attachments and limits); the message it was added to is then refused.
- A forward's files are downloaded, sealed and uploaded again while its request waits to be sent. With large files that takes as long as the transfers do, and Phoenix's other requests may wait behind it.

## Interoperability checks

The fixtures under `native/secure-messaging-pcem/tests/fixtures` contain public synthetic keys, TypeScript PCEK1 and PCEM1/2/3 messages, the old OneKey derivation result, and a Rust PCEK1/PCEM3 pair. Rust verifies the announcement byte for byte and decrypts all three TypeScript messages. The old TypeScript verifier accepted the Rust announcement and opened the Rust PCEM3 text and mentions. The fixture README provides the generator and verification instructions for the old checkout.

## Protocol core

The Rust [Secure Messaging core](../native/secure-messaging-pcem/src/lib.rs) ports public-key announcements, fingerprint verification and encrypted text from [ProtonnCord](https://github.com/ProtonDev-sys/ProtonnCord/tree/71b163eafdc345d9da769f219ad970b217aab431/src/equicordplugins/secureMessaging.desktop). It writes PCEM3 and reads PCEM1, PCEM2 and PCEM3.

Verified history can download encrypted attachment bundles from Discord's CDN. Downloads are bound to the expected channel, attachment ID, opaque filename, authenticated metadata, size and MIME limits before any preview or export. Partial, reordered, mixed-retry, tampered and cancelled transfers fail closed.

The Rust PCEM crate contains a transport-agnostic outbound upload transaction with typed reserve, credential-free PUT and commit stages, operation binding, context revalidation, deadlines, cancellation and ambiguous-commit handling. Its fake transports cover stage failures and malformed reservations. The host's `post_file` runs it against Discord with the signed-in session; protected conversations never fall back to plaintext attachments.
