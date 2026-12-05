# Phoenix internals

What ProtonnCord knows about Discord's native client and how each site is found. Addresses are RVAs in build 678271 and are only examples: every locator anchors on strings, data references and call order, never on fixed addresses.

## Message serialization

- `CreateMessage` is serialized by serde's derived `Serialize` (RVA `0x7528690`). Anchor: the only code that loads the field-name run `"CreateMessage" "mobile_network_type" "content" "nonce" "enforce_nonce" "tts" "message_reference" "allowed_mentions" "flags" "attachments" "sticker_ids" "activity" "application_id" "poll" ...` (at `0x1608c2ab`). The struct is in `rdi`:
  | Field | Offset |
  |---|---|
  | `content` | `+0xE0` |
  | `nonce` | `+0xF8` |
  | `enforce_nonce` | `+0x262` |
  | `tts` | `+0x263` |
  | `message_reference` | `+0x10` |
  | `allowed_mentions` | `+0x198` |
  | `flags` | `+0x258` |
  | `attachments` | `+0x110` |
  | `sticker_ids` | `+0x128` |
  | `mobile_network_type` | `+0x248` |
- The body never contains the channel ID; the caller puts it in the route. A gate at the serializer alone therefore cannot tell which conversation a message is for.

## REST requests

- Every Discord REST request runs through one async executor (RVA `0xc67ed7c`, about 14 KB). Anchors: its log strings `"rest gate: released"`, `"rest gate: waiting out the route's pause"` and the response field names `"retry-after" "code" "message" "captcha_key" "mfa" "error"`. It applies route rate limits, retries, captcha and MFA handling.
- On each attempt it calls the request builder (RVA `0x790d980`), which turns Discord's request description into an HTTP request and adds the account headers. Anchor: the only function loading the header-name run `"x-discord-mfa-authorization" "X-Fingerprint" "X-Installation-ID" "x-client-trace-id" "X-Context-Properties" "X-Captcha-Key" "X-Captcha-Rqtoken" "X-Captcha-Session-Id" "X-Audit-Log-Reason" "X-Failed-Requests" "If-None-Match"`. It has exactly one caller, the executor. This is the transport gate's site: everything sent to Discord's API passes here, after any feature code has finished with it.
- Common client headers (`User-Agent`, `X-Super-Properties`, `Accept-Language`, `X-Discord-Locale`, `X-Discord-Timezone`, `X-Debug-Options`, `X-Routing-Key`) are added by RVA `0x7a2a188`, reached through a small wrapper (`0x7a2a9aa`) that several feature-level request constructors call (e.g. `0x6c9a5e0`, near the send operation).
- The HTTP client underneath is `reqwest` (its `"error sending request"` message is present).

## Routes

- Routes are built with `format!`, and Rust's compact format templates are stored as literal-length bytes with `0xc0` marking each argument: `0a "/channels/" c0 09 "/messages"` is `"/channels/{}/messages"`. Each codegen unit has its own copy (eight copies of that template in this build), each loaded by one `lea`.
- The copy loaded at RVA `0x6c8bfe2` belongs to history fetching (`around` query). Which copy belongs to sending is still to be determined; the send operation found earlier is at RVA `0x6c9c240`, a caller of the serializer.

### Request description (observed at runtime)

The builder is `fn(out, client: &&Client, request: &Request, flag: u8)`. Logged with a development REST probe, since removed, during `cargo xtask smoke`:

- `client` (second argument) points at the client configuration: API base URL `https://discord.com/api/v9`, user agent, locale, and the account's **token**. The probe must never read it; it did once, and that log was deleted.
- `request` (third argument) for ordinary requests: the path is a `String` at `+0x218` (capacity) / `+0x220` (pointer) / `+0x228` (length), e.g. `/users/@me/entitlements`. The builder itself reads only optional header fields (`Option<String>`s at `+0xD8..+0x148`, an `Option` at `+0x10` with value 2 meaning none, `+0x1A0..+0x1B0`, `+0x1E8`, `+0x1F0`, `+0x208`).
- `/science` telemetry POSTs use a different layout: content type `application/json` as a `String` at `+0x158`, a header list at `+0x1A8`, an `Authorization` value under `+0x1F0` (redacted by the probe), and the path under `+0x218`.
- So the description is an enum or differs per request kind.
- The JSON body of a `/science` POST is a pointer and a length at `+0x170`/`+0x178`: `{"token":…,"events":[…]}`. The built request shares that buffer, so a change made there before the builder runs reaches the wire (a 16 KiB TLS record showed the emptied body). Found with `PROTONCORD_PROBE_TELEMETRY` in `native/host/src/probe.rs`.
- `/metrics/v2` bodies are not reliably reachable through the description; those reports are stopped where they are recorded instead (below).
- `protoncord.requests` (`native/host/src/requests.rs`) acts here, inside the transport gate: a stopped request has its route overwritten, in every buffer holding it (the executor's future or the description), with a path of the same length under `/protoncord-stopped`, so no length field changes, and an emptied one has every non-empty top-level array of its JSON body emptied and padded with spaces to its old length.
- The URL (`/api`, `/v{version}`, path, query) and a `traced request` span are assembled by RVA `0x7910bb0`, which the executor calls right after the builder.

### Message create body

- RVA `0x7528690` is called as `fn(out, &CreateMessage) -> Result<Body, _>`: `out` receives 9 qwords, and `out[0] == -1` means error. It is the request-body construction for `CreateMessage` (it references the struct's field names), not a serde `Serializer` callback.
- Its callers: RVA `0x6c9c240` (the send operation; it stores the 9-qword result at `+0x1120` of its state, after copying the 0x2A0-byte `CreateMessage` to `+0xE80` and 0x158 bytes from `+0xD00`), and RVA `0x6fa8ef0` (copies 0x2A0 bytes of `CreateMessage` and keeps the body result beside it before building the request).

## Send gates (implemented: native/host/src/send.rs)

Confirmed on a live test Phoenix with the send probe (the `probe-send` command, since removed), which only ever opened the @Protonn DM, found by name and confirmed by its "Message @Protonn" placeholder:

- `CreateMessage` (argument of the body construction at RVA `0x7528690`): `content` is a `String` at `+0xE0` (capacity, pointer, length), `nonce` at `+0xF8`, the destination **channel ID at `+0x228`** and the **sending account's user ID at `+0x230`** (both `u64`, not serialized). The body gate reads these and, in a protected conversation, swaps the text for ciphertext or empties it.
- The REST builder (RVA `0x790d980`) is `fn(out, client, request, flag)`; the route `String` is at `request+0x218`. The JSON body is not in the request description (only cached copies of the text are); after building it is reachable from `out` through the executor's frame (`out+0x68` → `+0x98` → `+0x98` pointer / `+0xA0` length in this build), so the transport gate finds it by content (a buffer that parses as a JSON message) within three pointers of `out`, and writes only to such a buffer. Bodiless requests (history GETs) find nothing and are left alone: an earlier version that trusted offsets overwrote other memory on a GET and crashed Phoenix.
- Verified: with both gates, a plaintext message to a protected DM had its text removed by the body gate and the 119-byte body passed the transport gate; with the body gate off, the transport gate blanked the 140-byte body and Discord refused the request ("Your message could not be delivered").
- Phoenix owns authentication and delivery of user-composed messages. Account discovery, history, rosters and encrypted uploads use the session `native/host/src/session.rs` recognises behind the builder's client parameter (see docs/secure-messaging.md); nothing from it is logged.
- A launch with `--home` (as the xtask harnesses use) bypasses the installed IFEO route with `DEBUG_ONLY_THIS_PROCESS`, so it loads the launcher's own runtime rather than the installed one.
- The route is read from the REST executor's future, not from the request description. The response gate's detour on the executor records the future being polled on the thread; the future keeps the route's pointer and length at `+0x1E8` (its working copy) and `+0x78` (the argument it was created with). `request+0x218` holds the route `String` for a send but a pointer for an edit, so it is only a fallback; if neither place holds a route, every pointer and length pair in the first `0x400` bytes of the future is tried. While any conversation is protected, a request whose route cannot be read at all is blanked if its body carries plaintext `content`.
- The transport gate accepts a body in a protected conversation only if every field is one of `MESSAGE_FIELDS` in `send.rs` and its text and attachments are exactly what a plugin sealed for that conversation (and, for an edit, that message). Upload reservations (`/channels/{id}/attachments`) are gated on the same route check.
- The response gate (the executor's detour) rewrites Discord's answer to a disguised upload reservation so the PUT goes to the loopback server (see below).

### Edits

- An edit is `PATCH /channels/{id}/messages/{id}`. Its body is not built by the `CreateMessage` construction: the caller makes a `serde_json::Value` and the executor passes it to the request body serializer. Anchor: the only function loading `"invalid Content-Type"`, which must have the executor as its only caller. It is `fn(out, value: &Value, request, _)`.
- `Value` layout in this build: an object's first three words are its entries' `Vec` (capacity, pointer, count), with entries of `0x68` bytes, the key `String` first and the value at `+0x18`. Every other kind has the top bit of its first word set; a string is `0x8000_0000_0000_0003` followed by the `String`.
- The edit gate is the serializer's detour. For an edit in a protected conversation it replaces the `content` string, in place, with the envelope the plugin's editor seals for that message, and authorizes that envelope for that message at the transport gate; otherwise it empties the string and the transport gate refuses the request. An envelope longer than the `String`'s capacity gets a new buffer from Phoenix's own allocator; the old buffer is erased but not freed, as Phoenix's deallocator is not located.
- Checked with `cargo xtask live-edit`, which sets `PROTONCORD_PROBE_LET_EDIT=1` so the send probe lets one edit of a message in the test conversation through.

## Editor text (implemented: native/host/src/editing.rs)

- When a message's editor opens, Phoenix asks one function for its starting text: `fn(out: &mut String, message: &Message)` (RVA `0x7fb6eb0`). Anchor: the only function containing `test byte ptr [rdx+0x201], 0x80` (the `IS_COMPONENTS_V2` bit of `Message.flags`), confirmed by its shape: it keeps `out` in `rsi` and tests the flag before any call, formats the message's content and moves a `String` into `out`.
- The detour runs after the original and, for the account's own message in a protected conversation, overwrites the envelope in `out` with the text the plugin opens it to. It writes into the buffer Phoenix allocated and only sets the length: the plaintext is always shorter than its envelope, and a text that would not fit is left alone.
- The same function is called by libdiscord's "last editable message" command (the Up arrow in an empty composer), so that path opens the plaintext too.

## Media viewer (implemented: native/host/src/projection.rs)

- Clicking media in a message opens the viewer through a content builder in `media_viewer.rs`: `fn(out, store, message: &Message, source, context)`. Anchor: among the callees of the function that loads the format template `"message {} is not cached"`, the one whose panic locations name `media_viewer.rs` and that reads the message and channel IDs of its third argument before calling anything.
- The builder reads attachments and embeds from the stored message, which for a projected row is still the envelope: the viewer then refuses the click and Phoenix hands the URL to the system browser. The detour passes the projected `Message` for that one call; the store keeps the envelope.

## Drafts and uploads (implemented: native/host/src/drafts.rs)

Observed with a drop probe, since removed, which dropped a test PNG on the @Protonn DM composer through Phoenix's own OLE drop target:

- Phoenix uploads a draft attachment when it is added: `POST /channels/{id}/attachments` with `{"files":[{"id","filename","file_size","is_clip","original_content_type"}]}`, then a PUT of the file to the `upload_url` of the answer. Images may be converted first (a PNG was uploaded as 34 bytes of WebP under its `.png` name).
- A send waits for its drafts' uploads. A refused reservation shows "Upload Failed" and the message is not sent; rewriting the route `String` at `request+0x218` does not change the URL Phoenix requests.
- The PUT honours a plain `http://127.0.0.1` upload URL. The answer is found by content a few pointers deep from the output of the REST executor (the builder's only caller), after it returns.
- A message with drafts is built by a different caller of the body construction, after the uploads. Its `CreateMessage` has the attachments `Vec` at `+0x110` (elements of `0xF0` bytes: `id` `+0x10`, `filename` `+0x28`, `uploaded_filename` `+0x40`, `description` `+0xA0`, `original_content_type` `+0xD0`, `is_spoiler` `+0xE8`; an absent optional string has capacity `usize::MAX`, an absent flag is 2), and nothing at `+0x228`/`+0x230`: the conversation comes from the drafts' reservations.

## Receiving (in progress)

- The functions loading message field names: RVA `0x70e8b80`, `0x7f79c80` (63 KB), `0x7fb2e20`/`0x7fb3620`, and `0x711c800`, which is the field matcher for `SnapshotMessage` (forwarded messages). Hooking `0x7f79c80` and `0x7fb2e20` and loading the @Protonn history (which holds a message with a known marker) did not show the marker in their output, so the main `Message` deserializer is elsewhere.
- Found since: the `serde_json` `Message` wrapper is the function loading the field-name run `"Message" "member" "timestamp" "tts" "reactions" "nonce" "webhook_id"` that also has `mov r8d, 0x2a0`; `native/host/src/projection.rs` finds `Message::drop` among its callees and builds the projected rows with it.

## Spotify (implemented: native/host/src/spotify.rs)

- The `libdiscord_ops_spotify` crate talks to `https://api.spotify.com/v1` (`/me/player/pause`, `/me/player/play`, `/me/player/devices`) and Spotify's dealer socket.
- Auto-pause: the only function loading `"spotify: playback auto paused"` (RVA `0xdce18a5`) is `fn(&self)`. It sends the `spotify_auto_paused` analytics event, logs, updates the notice state and spawns the `/me/player/pause` future (whose poll loads `"spotify: auto pause"`). Returning early skips all of it.
- Premium: the `Account` serializer (loads `"Accountconnecteddevices…"`) shows `premium: Option<bool>` at `+0x182` (0 false, 1 true, 2 unknown), next to `connected` `+0x180` and `show_activity` `+0x181`. Its only writer (RVA `0xdcc1764`, `mov cl,[r15]; mov [rax+182h],cl`) is a closure `fn(state, args: &[usize; 5], _)` with the account key at `args[0..2]`, a pointer to the new value at `args[2]` and the devices at `args[3..5]`; it only reads `args`, so a copy pointing at `Some(true)` stores Premium. Phoenix shows the `premium_required` step and its upgrade modal when it is `Some(false)`.

## Reply headers (implemented: native/host/src/blocked_messages.rs)

- The header above a reply ("Blocked message", "Original message was deleted", or the quoted text) is built by the only function loading both `"REPLY_QUOTE_MESSAGE_BLOCKED"` and `"REPLY_QUOTE_MESSAGE_NOT_LOADED"` (RVA `0x46a92d3`). It is `fn(out, &Message, _, _, _, store, _)`: the sixth argument is the store `is_message_blocked` takes. It has two callers in the message row builder (RVA `0x46ab2db`).
- The one that draws a chat message's header (call at RVA `0x46abfb5`) runs only for kind 19 (`cmp byte [rbp+kind], 0x13; jne none`), copies the 0xE8-byte result into the row's header slot, and the `none` branch writes `-1` into that slot's first qword: a header slot starting with `-1` means "no header". The other call boxes the header beside an interaction header and is left alone.
- The hook routes on the return address, so only that call can be answered with `-1`; reply previews elsewhere (channel list, notifications) are separate functions.
- Phoenix keeps a row's drawing while its message is unchanged, so after the filter changes, `projection.rs`'s row hook makes reply rows draw once more.

## Message rendering (implemented: native/host/src/render.rs)

- Plugins' renderers reuse the two sites above. Changed text goes through the row projection (`projection::rebuild_with_text`): the row's `Message` is cloned with the renderer's text, prepared by Phoenix's own `prepare`, and swapped in for the draw, as Secure Messaging's rows are. Hidden messages are left out by the timeline filter of `blocked_messages.rs`, which runs while any renderer may hide.
- `Message` fields read for the renderer's JSON (offsets in the `Message`, which is `ArcInner` + 0x10): attachments `Vec` length `+0xa0`, embeds `Vec` length `+0xb8`, author `Arc<User>` `+0x1c0`, content `Arc<str>` `+0x1c8`, ID `+0x1d8`, channel `+0x1e0`, flags (`u32`) `+0x200`, type (`u8`) `+0x29d`. The server is not found yet, so `guild_id` is always null.
- `User` (from its serializer, the largest function loading the run `"Useridusernamediscriminator"`, RVA `0x7f4fab0` in 0.1.0.2208), offsets in the `ArcInner<User>`: username `Arc<str>` `+0x40`, ID `+0x50`, `global_name` `Option<Arc<str>>` `+0x58`; `bot` comes from `blocked_messages.rs`. The serializer in 0.1.0.2498 (RVA `0xc98c8f0`) reads the same offsets.
- Small lines under a message are drawn by appending them to the text as Discord subtext (`-# line`).
- Leads for tags and colours on the author line, not used yet: the row renderer calls a function loading `"message-edited-"`, which calls the header builder (loads `"message-header-"`, `"name-{}"`, `"role-dot-"`, `"message-avatar-trigger-"`). The name element is built by a function the compact header calls too, given `(out, ElementId, name: Arc<str>)` the name read at `+0x1c8` of the header builder's fifth argument; the element is then pushed into the header's container as a child. The timestamp builder loads `"message-time-"`.

## Window frames (implemented: native/host/src/backdrop.rs)

- Each window has two DirectComposition targets. The topmost one holds GPUI's visual, whose content is a premultiplied-alpha flip swap chain; the one below holds a single visual in the theme's base colour. A window without the lower target is see-through on purpose.
- GPUI clears the back buffer to opaque white and draws a full-window quad in the base colour, then the scene. A frame that redraws only part of the window sets the dirty rectangle with `RSSetScissorRects` before binding the back buffer with `OMSetRenderTargets`; a frame that redraws all of it binds without a scissor. Phoenix draws no frames while nothing changes.
- Quads are uploaded through `Map`/`Unmap` of a dynamic buffer whose structure stride is 160 bytes, one `Quad` each. A record's first word is its draw order (the base layer is order 1 or below), its bounds follow from the third word, and the alphas of its colours are words 15, 20 and 25.
- A frame uploads its whole scene, also when it redraws only a rectangle. The buffer is mapped with `D3D11_MAP_WRITE_DISCARD` and GPUI fills only the quads of the scene, so the rest of the buffer is stale; the host marks every quad as it is mapped to tell them apart. All quads of draw order 1, the main interface, come in one upload in the order they are painted.
- A quad's content mask (words 6 to 9) clips it: a panel's border is a quad with the panel's bounds and a mask one pixel wide.
- A panel is a stack of fills with the same bounds. In a standard theme that is one or two surfaces in token colours; a gradient client theme paints an opaque colour and a gradient from clear to a second colour (tag 1, stop alphas 0 and 1) over them, sometimes twice, and paints the window, the server list, the sidebar, the chat and the toolbar over the chat each that way. The window's own fill shows only in the title bar, in a pixel between panels and around the account panel. Lowering every fill's alpha alike therefore leaves the chat about 1% see-through where one fill would be 25%; `fade_panels` works per stack.
- The palette lowers every surface token, and Phoenix paints more than panels in them: the Friends page's Active Now cards (in a window about 1920 wide) are fills in `card-background` over the see-through chat. Left lowered they stack over the panel, more opaque than it and less than themselves; `fade_panels` makes any fill in a lowered colour that is not a panel opaque again, at any draw order.
- The immediate context's vtable is the context's own copy, and Direct3D writes into it. Found with a hardware write breakpoint in cdb: `ID3D11DeviceContext1::SwapDeviceContextState` makes `d3d11!CContext::SetAllAmortized11` replace every slot with an "amortized" variant, and the next call on the context (`AcquireDevCtxIfaceNoSync` → `UnsetAllAmortized11`) writes the regular functions back, over any hook. Any call does that, so a call that changes nothing (`PSSetSamplers(0, 0, null)`) restores the table at once.
- Phoenix swaps the state of GPUI's context on the main thread in the middle of a frame, a few seconds after launch, and swaps a second context's state in pairs at startup and at every theme change. What it draws in the other state is not GPUI's scene. `GetMultithreadProtected` is false on these contexts.
- A redraw request (`WM_USER+5` with the validation token, `window::redraw`) makes no Direct3D call while GPUI's scene is unchanged. Phoenix's theme update (`update_saturation_inner`) draws every window whole, but only when a colour differs from the ones Phoenix holds; the first update of a session always draws. The host therefore gets a whole frame by moving the surfaces' alpha by two levels of 255 and running the theme update (`palette::redraw_windows`).
- Checked with `cargo xtask backdrop`, which reads colours from window captures: an image at launch, still there after Phoenix connects, the interface over it, no traces left by hovering and scrolling, an animated GIF changing by itself, clearing the theme, an image that is ready only after Phoenix has drawn, and at the default `surfaces` every flat pixel being three parts Phoenix's own colour and one part the image; and in a 1920x1080 window with `surfaces` at 0.35, each flat pixel being as see-through as the panels or solid, before and after the pointer crosses the friends and the cards.

## Theme colours and fonts (implemented: native/host/src/palette.rs, theme.rs, fonts.rs)

- The token table is the themes JSON built into Phoenix (`mana-gpui-tokens\src\tokens\themes.rs`, loaded by the function that loads `"built-in theme file parses"`): `{ name, author, url, generated, themes: [...] }`, each theme `{ name, id, mode, colors, shadows, high_contrast }`. The four themes are `dark`, `light`, `midnight` and `darker`, each with the same 749 colours, which is what a theme's `base` copies. `shadows` are lists of offsets, blurs and `hsla` per elevation; nothing outside that JSON holds radii or spacing, which are in Phoenix's code.
- `Colors` ends with a `saturation: f32` after the tokens. Writing a lower value there in a resolved palette changed nothing on screen, so a theme's `saturation` is applied to the token colours themselves.
- A gradient client theme's panel, seen with `PROTONCORD_PROBE_PANELS=1` (which logs the base layer's panel stacks every five seconds while a theme colours panels): the window is three token surfaces, an opaque fill and a gradient from clear to that colour; the server list is only the opaque fill and the gradient; the chat is two token surfaces then the opaque fill and gradient twice; its toolbar only the client theme's pair. `recolour_panels` in `backdrop.rs` drops the client theme's fills (from the opaque fill under the first gradient up) where token surfaces lie under them, or under a panel painted before them, and the frame hooks run for that without a background.
- Font families are static strings in many codegen units (`gg sans`, `gg sans mono`, `ABC Ginto Nord`, `ABC Ginto Discord Nord`), built into `gpui::Font`s all over Phoenix. Every one reaches `TextSystem::resolve_font(&self, &Font) -> FontId`, the only function that raises `failed to resolve font '…' or any of the fallbacks` (from a cold function it calls; the message is a format template, a length byte then the text, which is what the `lea` loads). `fonts.rs` hooks it and passes GPUI a bitwise copy of the font with its family swapped for the chosen one, as a static `SharedString`. GPUI caches font IDs by `Font`, so the swapped font gets its own entry and a change shows on the next frame.
- `gpui::Font` is 48 bytes: `family` (`SharedString`, 24: a tag byte, below 0x18 an inline string of that length, 0x18 a `&'static str`, 0x19 an `Arc<str>`), `features` and `fallbacks` (an `Arc` and an `Option<Arc>`), `weight` (`f32` at +0x28) and `style` (a byte at +0x2c). The font cache's entries are 64 bytes, the font then a `Result<FontId>` whose tag is at +0x30; the hook checks for that before it is installed.

## Dialogs over the window (implemented: native/host/src/settings/overlay.rs)

A composer menu is a dialog: drawn over the whole window, the mouse kept from what is under it, its rows scrolling. GPUI has all three, and the host reaches each from `Div`'s `AnyElement` constructor, which the page builders already locate. Each is found by itself and a dialog is drawn without what was not found: clipped to the conversation, letting the mouse through, or placed by an estimate of its height.

- An `AnyElement` is 32 bytes: the frame arena's pointer and validity, then the element's vtable at +0x10. The vtable is drop, size, alignment, then `inner_element`, `request_layout`, `prepaint`, `paint` and `layout_as_root`; some slots are `jmp` stubs. Every element's constructor allocates in the frame's arena through one function, called with a closure in the caller's frame and the closure's vtable.
- `Deferred` is its child, an `AnyElement`, then a priority. Its `prepaint` hands the child to `Window::defer_draw`: it is painted after everything else, outside what its parents clip to, and its hitboxes are over everything's. `AnyElement::new::<Deferred>(out, deferred)` is the one caller of the arena function whose stored `prepaint`, or what that calls, has a panic location in `elements\deferred.rs`. The host builds the `Deferred` by hand around a `Div`.
- `Interactivity` (boxed, at `Div` + 8) holds `hitbox_behavior`, a byte that is `Normal`, zero, in a new `Div`; 1 is `BlockMouse`, GPUI's `occlude()`. It is found by following calls down from `Div`'s `prepaint` to the one function where `should_insert_hitbox` answers in `al` and a byte of the `Interactivity` becomes the fourth argument of `insert_hitbox`; `Interactivity::default` must leave that byte zero.
- `Interactivity::element_id` is an `Option<ElementId>`, 40 bytes, `None` being tag 0xff. `Div`'s `request_layout` first asks whether it has one and clones the one it has; the clone switches on the tag through a table, and case 2, `Name(SharedString)`, reads the string 8 bytes in. With an ID and `overflow` set to scroll on both axes (3 in each byte of the `StyleRefinement`'s `overflow`), a `Div` scrolls with the wheel and keeps its place between frames. GPUI draws no scrollbar.
- A blocking hitbox over Phoenix's title bar stops it moving the window: Windows is told `HTCLIENT` there instead of `HTCAPTION`. The minimise, maximise and close buttons answer either way. The title bar is 32 pixels tall, and the dialog's mouse guard starts below it; its shade, which only paints, covers it too.
- There is no window-relative position in a `Div`'s layout. The dialog stands on the composer, whose foot is the window's: a box as tall as the window's client area standing on the composer is the window, top to bottom. It is as wide as the composer, so the dialog is centred on the conversation.
- Checked with `cargo xtask live-menu`: the dimming of the DM list and title bar, a click and the wheel under the shade changing nothing, the title bar's hit tests with and without the dialog, and a long menu in the smallest window scrolling to its end under a heading that stays.

## Performance metrics (implemented: native/host/src/metrics.rs)

- Phoenix records metrics in `ops\monitoring.rs`: a count (`increment`, many callers) and a distribution (few callers) each call a record function, which calls a flush. The sender that posts batches to `/metrics/v2` is elsewhere.
- Found per build: the path `external/…/ops\monitoring.rs` (from the last `external/` before the name), the panic `Location`s pointing at it (pointer, then matching length), the functions that load them, and among those the two that call one which itself calls another. The count is the one with more callers. Each stores the field name `name` (`C7 ?? 6E 61 6D 65`), which the check requires.
- Each recorder is hooked with a naked stub that returns at once while a plugin asks for no metrics and otherwise jumps to the original with every register and stack argument untouched. Skipping a distribution leaks its small owned argument.
- This is the first tweak in `native/host/src/tweaks.rs`: a tweak names its sites, finds and checks them, and installs before Phoenix's entry point; the site cache, the Developer page and the log pick it up from the `TWEAKS` list.

## Client tweaks (implemented: native/host/src/client)

`protoncord.client` names small tweaks, each a tweak in `tweaks.rs` that does nothing until a plugin asks.

- **Window title.** Phoenix titles its windows with `SetWindowTextW`, as `#general | Server - Discord`, `Friends - Discord` or `Discord`, again on every change of view. The `title` tweak replaces the function's slot in Phoenix's import table, keeps the last title Phoenix gave each window, and retitles them when the text changes or the tweak ends.
- **Keybindings.** The keybindings are a static table of 0x48-byte entries: the action's name (`&str`), the function that makes the action, the Windows keys and the Mac keys (each a slice of `&str`, such as `mod+shift+h`), then the context (`Workspace`). `TOGGLE_HELP` is `mod+shift+h` and `f1`, and no other entry has F1. The table (79 entries in build 678271) is read by functions that loop over it with `cmp r12, 0x1638`.
- **Key presses.** GPUI's message loop gives each `WM_KEYDOWN` and `WM_SYSKEYDOWN` to the window's key handler before `TranslateMessage` and `DispatchMessageW`, so a key press never reaches the window procedure. Anchor: the only `mov eax, [rbp+message]; and eax, 0xfffffffb; cmp eax, 0x100; jne`, followed by `add rcx, 0x10; call handler`. The handler is `fn(window + 0x10, wparam, lparam)` and answers in `al` and `rdx`: `al == 1` with `rdx == 0` means it took the key and the loop drops the message. `no-f1` answers that for F1.
- F1 opens the help centre with `ShellExecuteW` on `https://support.discord.com`; `cargo xtask plugin-check no-f1` presses F1 with `PROTONCORD_PROBE_OPEN`, which refuses and logs shell opens, so nothing reaches the browser.
- **Trusted links.** Before opening a masked link Phoenix asks two questions, each `fn(ops, &str) -> bool`: is the domain trusted (Discord's own host always is), and is the protocol trusted. Both read the lists kept in local storage under `libdiscord.masked_link.trusted` (`trustedDomains`, `trustedProtocols`). A no opens `MaskedLinkDialog` ("Leaving Discord"), whose "Trust ... links from now on" asks again and then adds to the list. Anchor: the functions that load the key's `&str`, their callers, less those that call another caller; one function calls both questions. In build 678271 the writers load the key too; in 0.1.0.2498 only the reader does. `always-trust` answers yes to both.
- **Taskbar badge.** Unread mentions show as an overlay icon on the taskbar button, through the shell's `ITaskbarList3`, which one function creates (the only code that loads `CLSID_TaskbarList`). Its callers add thumbnail buttons (vtable `0x78`, `0x80`), set progress (`0x48`, `0x50`) and set the overlay through a small wrapper of `SetOverlayIcon` (`0x90`): `fn(&ITaskbarList3, hwnd, hicon, description)`. `no-system-badge` passes it no icon, which removes the overlay.

## Menus (implemented: native/host/src/menus.rs, native/host/src/translation/phoenix.rs)

- The message menu builder (anchor `"MessageContextMenu"`, the one Translate hooks) is `fn(out, options, source, cx, rem: f32, a: u8, b: u8, window) -> out`. The message is at `options + 0x70`. It builds sections as `Vec<Vec<Item>>` and its last call flattens them into the `Vec<Item>` it returns in `out` (capacity, pointer, length), with a separator between sections. So plugin items are pushed onto `out` after the original returns, with Phoenix's own `Vec<Item>::push`, the function Translate hooks to place its item.
- An item is eight-byte aligned. Its first word is the variant: 2 is an action item, 4 a separator with no payload. An action item is `[2, 0, Rc<dyn Fn> pointer, vtable]`, then its base from +0x20, built by the base constructor from a `SharedString` label. The ID setter takes the item and a `&'static str`.
- The item's size and offsets change between builds, so the host reads them from the code at startup:
  - The size is the byte count `Vec<Item>::push` copies (`mov ecx, size` before `rep movsb`): 0x1f8 in 2208, 0x210 in 2498.
  - The icon is a `u16` in the base. Phoenix's icon setter (`fn(out, item, icon)`) calls an inner function that writes it with `mov word [rax + disp], cx`; the icon is at 0x20 + disp. That is +0x1d0 in 2208 and +0x1e8 in 2498.
  - Disabled is the byte 0x15 after the icon: +0x1e5 in 2208, +0x1fd in 2498.
- Icon numbers also change between builds. The host reads each from the builder: the `mov r8w, icon` before the icon setter call that follows the item's ID. Copy Text (`copy-text`) is 0x99, Copy Message Link 0x177, Copy Message ID 0x15b, Search with Google 0x184 and message details 0x7b in both builds. Opening a link outside Phoenix is 0x2b3 in 2208 and 0x46 in 2498. An item without an icon shows its label where the icon would be.
- 2498 reads the message's ID and channel together (`movups xmm, [reg + 0x1d8]`) where 2208 reads them one by one, and its builder frame offsets moved; the host accepts both. Translate's content and row sites are not found in 2498, so Translate is off there, but plugin menu items work.
- The click is an `Rc<dyn Fn>`: `{strong, weak, closure}` with the vtable `{drop, size, align, call ×3}`. It runs on the UI thread, so the host only queues the plugin's handler there.
- A message: attachments `Vec` at +0x90, embeds at +0xa8, author `Arc<User>` at +0x1c0, content `Arc<str>` at +0x1c8, ID at +0x1d8, channel at +0x1e0, flags `u32` at +0x200, kind `u8` at +0x29d.
- A user (from its serializer): username `Arc<str>` at +0x30, ID at +0x40, global name `Option<Arc<str>>` at +0x48, avatar at +0x58, bot and system bytes at +0x8a and +0x8b. Inside the `Arc` each is 0x10 further on.
- Other menus, for later: the user menu builder loads `"guild channel user menu"` and `"devmode-copy-id-{}"`; a guild channel's has Copy Channel ID and Mark As Read; an image's loads `"image-context"`; a DM's, the media viewer's and the expression picker's are separate builders.
- The test `the_message_menu_plans_on_every_windows_build` reads the layout and icons from every Windows x64 build kept on disk. Checked live with `cargo xtask plugin-check copy-message-timestamp`, `view-raw` and `base-decoder` on 2208: a right-click posted to a sent line in the test DM opens its menu, the plugin's item is clicked from OCR, and the clipboard and the plugin's window are read back.

## Gateway events (implemented: native/host/src/events.rs)

- Phoenix applies gateway dispatches through a registry in read-only data: 24-byte entries `(name pointer, name length, handler)`, one per event name, kept twice. Some names also appear once in other tables (an actions table has its own `MESSAGE_DELETE`), so the locator takes, per name, the handler with the most entries.
- A handler is `fn(out, store, &Dispatch, effects)`. `Dispatch` is `{name, name length, data, data length}`, and `data` is the event's `d` as raw JSON text. `store` is the client state `MessageStore::get_message(store, channel, id)` takes, so the hook reads what a message said before the handler applies an edit or a delete.
- `MESSAGE_DELETE` and `MESSAGE_DELETE_BULK` share a handler, and so do `CALL_CREATE` and `CALL_UPDATE`. Handlers run on several pump threads, one dispatch at a time.
- A message the account deletes leaves the store when Discord answers the request, before the gateway's `MESSAGE_DELETE` for it, so the store no longer has its text then. The host also remembers the newest messages it saw arrive for that case.
- `READY` is not applied through the registry: the batch applier (the function loading `"dispatch didn't apply"`) handles it itself, so there is no `READY` event yet.
- A `Message` in the store has the author `Arc<User>` at `+0x1c0` (user ID at `+0x50` in the Arc), the content `Arc<str>` at `+0x1c8` (pointer, length; text at `+0x10`), the ID at `+0x1d8` and the channel at `+0x1e0`.

## Slash commands (implemented: native/host/src/commands.rs)

- Phoenix's built-in commands (`/shrug`, `/tableflip`, `/tts`, `/nick`, `/thread`, `/kick` and the rest, 17 in build 678271) are two static tables of 0x58-byte records. A record: availability kind (+0x00, 0 always, 1 group DM, 2 TTS permission, 3 nickname, 4 thread, 5 permission bits in the payload, 6 an experiment, 7 GIFs and stickers, 8 scheduling), payload (+0x08), name `&str` (+0x10), i18n key (+0x20), description (+0x30), options pointer and count (+0x40, +0x48), a "shown" byte (+0x50) and the command's number (+0x51; its ID is `-N`).
- An option record is also 0x58 bytes: constraints (+0x00..0x18), name (+0x20), key (+0x30), description (+0x40), required (+0x50), "has required" (+0x51), choices (+0x53) and Discord's option type (+0x54: 3 string, 4 integer, 6 user).
- The second table is the one the lists walk. Seven `lea start` / `lea end` pairs build the autocomplete and the command lists; each collects through a filter on the shown byte and an availability check, `fn(store, kind, payload, channel) -> bool`, which loads `getBuiltInCommands`. The parse of typed text (`/name ...`) walks it with `cmp reg, size` and an end `lea`. A lookup by ID uses pointer arrays to the original records, so plugin commands are not found by ID.
- The description is looked up by i18n key and falls back to the record's own text when the key is unknown: the host's records use a key Phoenix has no string for.
- The host copies the second table into memory it allocates near the image, adds 128 empty slots after the built-ins, and points the `lea`s and the size compare at the copy. A slot has availability kind `0x50434D44`, which only the host's detour of the availability check answers (true while a plugin holds it). Freed slots wait 10 s before reuse, as a list being drawn may still hold one.
- Running a command: Phoenix's run of a built-in, `fn(out, ..., name_ptr, name_len, ...)`, formats `unknown command /{}` (a 17-byte template starting `unknown command /` then `0xC0`) for a name it does not know. Its first call parses the options into a `Vec` of 0x30-byte entries: the name `String`, then the value (a `String`, or `i64::MIN` then an integer). Its output's tag 0 is text to send (a `String` at +8, then the TTS flag at +0x20), the same `/shrug` uses; -1 is an error `String`.
- The run's third argument is the conversation's ID.
- The host's detour of the run lets Phoenix parse the options (captured by a detour of the parser), lets the run fail, and then writes tag 0 over the output with the plugin's text to send. Text that is empty sends nothing and clears the message box, as a sent command does; a notice and "nothing" are that. An error (`-1`) only reaches Phoenix's log as `built-in command failed`, and leaves the command in the message box, so notices are shown in a window of the host's instead.
- Phoenix runs a command two or three times for one send, from the places that handle the message box (all through one function with five callers). The host asks the plugin once and gives the same answer to the runs that follow within 1.5 s for the same command and options.
- The function that names the built-in command of an application command (`cmp qword [rcx+flag], 1; jne none; mov rax/rdx, [rcx+name]`) has no unwind data, so its first 14 bytes become an absolute jump to a stub that answers plugin commands by name and repeats those instructions for the rest.
- The option lookup that says whether an option is required reads the first table by name, and is detoured for plugin commands.
- Phoenix 0.1.0.2498 changed three things. It has one table (17 records), which the lists and the option lookup share. The parse of typed text is unrolled: one function calls a matcher `fn(out, text, length, record)` once per record, each record loaded with `lea r9` just before (`out[0]` is the record when the name matches, else 0), and then keeps the longest match among the records after the first. The host detours the matcher: asked about the first record, it tries the host's slots in use first. The run of a built-in no longer parses the options: its caller does, and passes `&Vec` of the same 0x30-byte entries as the seventh argument. Its output and its third argument (the conversation) are unchanged.
- Either way the run hands the parsed options to a call whose third argument is the end of their slice (`lea r8, [len + len*2]; shl r8, 4`). The host tells the two forms apart by whether a parser call comes before that one.

## Still to find

- Where the message-create body ends up in the request description the executor sends (offset and type, e.g. `Bytes` or a multipart form). The transport gate works without it by finding the body by content near the builder's output, so this would only remove that search.
- How to release a `Message` or `PreparedMessage` reference the projection took: rows it rebuilt keep theirs until Phoenix exits (see "Known limitations" in docs/secure-messaging.md).
- Which message a reply preview, notification or forwarded snapshot is drawing when the markdown hook decrypts its text: the hook sees only the text, so the copy check of the row projection cannot be applied there.
