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

Use the lock button in a DM or group DM composer bar to turn on Secure Messaging and share your signed key announcement. Peers running either client can do the same. Your local fingerprint is shown in Settings → Plugins → Secure Messaging, and each peer's fingerprint appears in the conversation's lock menu with a **Verify** button. A Verify button approves only the fingerprint it was drawn with (its ID carries the first 32 characters): if a newer announcement from that peer arrives before the click, the click is refused rather than trusting a key the menu never showed. In a group, enabling defaults to verified participants (or all current participants if none are verified yet) and preserves an existing selection for the same membership; excluded participants can be re-included from the lock menu.

Phoenix requires explicit fingerprint approval on first use. A new signed key announcement from a previously trusted peer blocks conversations selecting that peer. A same-key re-announcement leaves the earlier publication timestamp intact, so it cannot conceal an intervening replacement. Phoenix can approve a replacement fingerprint directly and retains the retiring key for eligible history. Re-enable the conversation to pin the new selection. The old client uses separate forget and trust steps. Phoenix checks live group membership before sending and keeps protection active during review.

Phoenix writes the outgoing counter before releasing ciphertext to the host. For an imported or OneKey-derived identity, Phoenix advances the counter to a clock-based floor when needed to reduce collisions with an independent old-client counter. A shared identity has independent stores across both clients. Use one sender at a time for that identity if the two clients might generate overlapping counters.

Incoming messages must pass canonical parsing, sender trust and signature checks, recipient-key unwrapping, body authentication, and replay checks. Phoenix keeps up to 4,096 replay records per account. The same authorized Discord message can be fetched again. Copies under another Discord message ID, reused counters or envelope IDs, and rollbacks to superseded edits are rejected. Phoenix processes server message IDs and therefore omits the old client's optimistic-ID rebinding and manual recovery. The worker reads the newest 50 entries in configured conversations, including when protection is off, and rechecks them for key changes and edits. Earlier history outside that window remains encrypted in Phoenix.

Messages decrypt as Phoenix draws them, through two host hooks:

- The **markdown hook** passes each envelope and the conversation on screen to the plugin, which picks the sender among this account and the trusted peers by the envelope's signing key, authenticates and opens it, and Phoenix caches the text. It sees envelope text only, not the Discord record it is drawn for. A well-formed key announcement shows as a short note; other text behind the `PCEK1:` prefix is left as it is.
- The **row projection** knows the row. For each drawn message it opens the envelope as that message: posted by its author, in its conversation. That is where decrypted files, images and link embeds come from. When the account can open an envelope, but not as the row's own message, the row shows "⚠️ Not shown: this encrypted message was not written here by this person. It may be a copy of someone else's message." in place of the plaintext. That covers a byte-for-byte copy of an envelope posted by someone else or in another conversation, and an envelope signed with a key its owner had retired before posting it.

What the copy check does not cover: until a row's projection lands (normally well under a second), the markdown hook may already have drawn the plaintext; and reply previews, notifications and forwarded snapshots are drawn by the markdown hook alone, so a copy shows the original plaintext there. A copy never shows text its real author did not write, and the reader below always binds plaintext to its authenticated record.

The history worker additionally verifies the newest 50 records of the conversation whose lock menu was opened (and of conversations needing review), records replays and key changes, and registers your own messages as you send them.

The lock in a DM or group DM opens Secure Messaging for that conversation, a dialog over it: the **Encrypt** switch (with the reason when sending is blocked), **Received files**, everyone in the conversation under **Recipients** with the fingerprint of the key each is known by, and your own fingerprint under **Your key** with **Share** to post your key again. A recipient whose key is new has **Verify** beside the fingerprint to compare; in a group each verified recipient has a switch for whether messages are encrypted to them. Four recipients are listed at a time. The rest of the window is dimmed and takes no clicks while the dialog is open; in a small window its rows scroll. **Close** closes it.

Open the conversation’s lock menu and choose **Received files** → **Open** to follow the latest verified message. **Older** and **Find by message ID** keep the selected message in view as history changes. If that record disappears, the reader displays its availability status. An edit invalidates its previous text and any open attachment preview. Use **Open files** on the verified record to inspect its attachments.

## Attachments and limits

Phoenix refuses outgoing PCEM text that would exceed Discord's 2,000-character limit. Shorten the message or select fewer recipients. Stickers, rich embeds and polls stay blocked in protected DMs. A forward is sent as an encrypted copy (see Forwarding).

Attach files in a protected conversation as anywhere else: with the **+** button, drag-and-drop or paste. They appear in Phoenix's composer as usual, and send with the message's text when you press Enter. Phoenix uploads a draft as soon as it is added, so in a protected conversation the host keeps that upload on the computer:

- The draft's upload reservation goes to Discord with its file name replaced by random characters of the same length. Discord learns its size, its type, its extension and the length of its name, when it is added rather than when the message is sent.
- The upload URL in Discord's answer is replaced with one on the host's loopback server (`127.0.0.1`, token-gated), so Phoenix's upload of the file lands there and is kept in memory.
- When the message is sent, the body gate passes its text and those files to Secure Messaging, which seals them as one PCAF bundle (up to 10 files, 500 MiB in total, and your account's Discord upload limit) with the text as its caption, and wraps the `PCEA2` descriptor in PCEM3 for the selected recipients. The host uploads the ciphertext to Discord's upload bucket without credentials and rewrites the message to carry the envelope and the opaque `pc-<id>-<n>.pcaf` attachments in place of the drafts. A message with attachments is let through only with exactly the encrypted names that send authorized.

If any step fails, the message's text is removed and Discord refuses it, so nothing unencrypted is sent. A message whose files did not go through the loopback server (their reservation was not seen as one for a protected conversation) is refused whole: its body is blanked before it leaves. The draft upload fails closed too: a reservation is not sent when more than 32 files are already awaiting Discord's answer, and when the loopback server cannot take a draft, the upload URL in Discord's answer is emptied, so the upload fails instead of sending the file to Discord. One gap remains: if the host never sees Discord's answer to a reservation it disguised, Phoenix uploads that draft to Discord's bucket unencrypted (under the random name, attached to no message). The host logs an error when an answer is 30 seconds overdue.

For received PCEM attachment messages, Phoenix authenticates and decrypts the bundle in memory, serves the decrypted bytes only over an authenticated loopback URL (`127.0.0.1`) that is zeroized on eviction or unload, and projects the real attachment metadata (images, videos, audio, and files) directly into Phoenix's native message renderer. Clicking a decrypted image or video opens it in Phoenix's own media viewer, as for any other message. The verified-history reader in the lock menu also remains available to inspect or export files directly.

The loopback server answers only paths that carry its 256-bit random token. Every answer has a `Content-Security-Policy` that sandboxes it and allows no scripts, `X-Content-Type-Options: nosniff` and `Cross-Origin-Resource-Policy: same-origin`; only images (not SVG), video and audio are served `inline`, and everything else as a download, so a decrypted file opened in a browser cannot run script against the server. Request lines and headers are limited to 8 KiB each, 64 headers a request and 128 connections at once.

Links in decrypted messages are unfurled through Discord's `/unfurler/embed-urls` endpoint and rendered as native embeds. This tells Discord the links (up to 10 a message), though not the rest of the text.

A message whose text travels as a detached `message.txt` shows its first 48 KiB in chat; the reader saves the whole file.

The outgoing body gate replaces text with PCEM or clears it on refusal. Every request into a protected conversation is then checked where Phoenix serializes its body, before the request is built: it must be a canonical wire payload authorized for that conversation on the body path, and any body with a field a message can carry (text, embeds, a poll, components, stickers, attachments) is checked, so a message without text is refused like one with plaintext. A body that cannot be found or read there is not let go: the request's route is overwritten, so it reaches nothing. The transport gate, in the request builder, checks again any body it can find that the serializer did not pass.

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

- Decryption for display does not know when a message was edited. An envelope signed with a retired key is accepted for display when the message was created, and the envelope says it was sealed, before the key was retired; the history worker and the reader check the edit time too.
- A row the projection rebuilt (one with files, embeds, or text the markdown hook had not drawn) leaves its decrypted message object, a few kilobytes of text and attachment metadata, in Phoenix's memory until Phoenix exits: the host has no safe way yet to release Phoenix's own reference counts. Decrypted file bytes are not affected; they live in the media cache (256 MiB, 128 files) and are zeroized on eviction or unload.
- The copy check above does not cover reply previews, notifications and forwarded snapshots.
- A draft's file still reaches Discord unencrypted if the host never sees Discord's answer to its disguised reservation (see Attachments and limits); the message it was added to is then refused.
- A forward's files are downloaded, sealed and uploaded again while its request waits to be sent. With large files that takes as long as the transfers do, and Phoenix's other requests may wait behind it.

## Interoperability checks

The fixtures under `native/secure-messaging-pcem/tests/fixtures` contain public synthetic keys, TypeScript PCEK1 and PCEM1/2/3 messages, the old OneKey derivation result, and a Rust PCEK1/PCEM3 pair. Rust verifies the announcement byte for byte and decrypts all three TypeScript messages. The old TypeScript verifier accepted the Rust announcement and opened the Rust PCEM3 text and mentions. The fixture README provides the generator and verification instructions for the old checkout.

## Protocol core

The Rust [Secure Messaging core](../native/secure-messaging-pcem/src/lib.rs) ports public-key announcements, fingerprint verification and encrypted text from [ProtonnCord](https://github.com/ProtonDev-sys/ProtonnCord/tree/71b163eafdc345d9da769f219ad970b217aab431/src/equicordplugins/secureMessaging.desktop). It writes PCEM3 and reads PCEM1, PCEM2 and PCEM3.

Verified history can render safe local link cards from authenticated plaintext and download encrypted attachment bundles from Discord's CDN. Downloads are bound to the expected channel, attachment ID, opaque filename, authenticated metadata, size and MIME limits before any preview or export. Partial, reordered, mixed-retry, tampered and cancelled transfers fail closed.

The Rust PCEM crate contains a transport-agnostic outbound upload transaction with typed reserve, credential-free PUT and commit stages, operation binding, context revalidation, deadlines, cancellation and ambiguous-commit handling. Its fake transports cover stage failures and malformed reservations. The host's `post_file` runs it against Discord with the signed-in session; protected conversations never fall back to plaintext attachments.
