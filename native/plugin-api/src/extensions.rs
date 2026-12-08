use super::*;

pub const TRANSLATION_INTERFACE_NAME: &str = "protoncord.translation";
pub const QUESTS_INTERFACE_NAME: &str = "protoncord.quests";
pub const EXTENSION_INTERFACE_VERSION: u32 = 1;
pub const QUESTS_INTERFACE_VERSION: u32 = 2;
pub const SPOTIFY_INTERFACE_NAME: &str = "protoncord.spotify";
pub const SPOTIFY_INTERFACE_VERSION: u32 = 1;
/// Phoenix treats the linked Spotify account as Premium, so Listen Along
/// is offered and started without the upgrade prompt.
pub const SPOTIFY_PREMIUM: u32 = 1;
/// Phoenix no longer pauses Spotify while you talk in voice.
pub const SPOTIFY_NO_AUTO_PAUSE: u32 = 2;

pub const REQUESTS_INTERFACE_NAME: &str = "protoncord.requests";
pub const REQUESTS_INTERFACE_VERSION: u32 = 1;
/// Keep the request, with every list at the top of its JSON body emptied.
pub const REQUEST_EMPTY: u32 = 1;
/// Send the request to a path Discord does not serve, with its body blanked.
pub const REQUEST_STOP: u32 = 2;
/// The most rules one plugin may set.
pub const MAX_REQUEST_RULES: usize = 64;
/// Discord records no performance metrics, so its `/metrics` reports are
/// empty.
pub const REQUESTS_NO_METRICS: u32 = 1;

pub const MENUS_INTERFACE_NAME: &str = "protoncord.menus";
pub const MENUS_INTERFACE_VERSION: u32 = 1;
/// A message's menu: right-click on a message.
pub const MENU_MESSAGE: u32 = 1;
/// A user's menu: right-click on a name or an avatar, or a DM in the list.
pub const MENU_USER: u32 = 2;
/// A channel's menu: right-click on a channel or category in a server's
/// list.
pub const MENU_CHANNEL: u32 = 3;
/// A server's menu: right-click on a server's icon.
pub const MENU_GUILD: u32 = 4;
/// A message's menu opened on an image or attachment in it. The items go
/// in the message's menu, shown only when one was right-clicked.
pub const MENU_MEDIA: u32 = 5;
/// An emoji's menu.
pub const MENU_EMOJI: u32 = 6;
/// A message's menu opened on a link in it (since the host that added
/// it; older 1.9 hosts refuse it). The items go in the message's menu,
/// shown only when a link was right-clicked.
pub const MENU_LINK: u32 = 7;
/// A server role's menu: right-click on a role in a profile (since the
/// host that added it; older 1.9 hosts refuse it).
pub const MENU_ROLE: u32 = 8;
/// The most items one plugin may add.
pub const MAX_MENU_ITEMS: usize = 32;
/// Show the item only on messages that have text.
pub const MENU_ITEM_NEEDS_TEXT: u32 = 1;
/// Show the item only on messages that have a sticker (since the host that
/// added it; older 1.9 hosts refuse it).
pub const MENU_ITEM_NEEDS_STICKER: u32 = 2;
/// Show the item only on messages that have an attachment, outside
/// conversations Secure Messaging protects (since the host that added it;
/// older 1.9 hosts refuse it).
pub const MENU_ITEM_NEEDS_ATTACHMENT: u32 = 4;
/// Show the item only on messages the signed-in user may manage: their own,
/// and others' in a server they own or where their roles give Administrator
/// or Manage Messages (a channel's own permission overrides are not read).
/// Since the host that added it; older 1.9 hosts refuse it.
pub const MENU_ITEM_NEEDS_MANAGE: u32 = 8;
/// Show the item only on messages that show embeds: they have some and
/// `SUPPRESS_EMBEDS` is not set (since the host that added it; older 1.9
/// hosts refuse it).
pub const MENU_ITEM_NEEDS_EMBEDS: u32 = 16;
/// Show the item only on messages with `SUPPRESS_EMBEDS` set (since the
/// host that added it; older 1.9 hosts refuse it).
pub const MENU_ITEM_NEEDS_SUPPRESSED_EMBEDS: u32 = 32;
/// No icon beside the item.
pub const MENU_ICON_NONE: u32 = 0;
/// Phoenix's Copy icon, as on Copy Text.
pub const MENU_ICON_COPY: u32 = 1;
/// Phoenix's link icon, as on Copy Message Link.
pub const MENU_ICON_LINK: u32 = 2;
/// Phoenix's ID icon, as on Copy Message ID.
pub const MENU_ICON_ID: u32 = 3;
/// Phoenix's search icon, as on Search with Google.
pub const MENU_ICON_SEARCH: u32 = 4;
/// Phoenix's arrow out of a box, for opening something outside Phoenix.
pub const MENU_ICON_OPEN: u32 = 5;
/// Phoenix's i in a circle, for details.
pub const MENU_ICON_DETAILS: u32 = 6;

pub const SEND_INTERFACE_NAME: &str = "protoncord.send";
pub const SEND_INTERFACE_VERSION: u32 = 1;
/// A send hook's answer: leave the message as it is.
pub const SEND_PASS: u8 = 0;
/// A send hook's answer: send what it wrote to the sink instead.
pub const SEND_REPLACE: u8 = 1;
/// The largest body a send hook may write.
pub const MAX_SEND_BODY: usize = 256 << 10;
/// The most text `insert_text` types, in bytes. Since ABI 1.9.
pub const MAX_INSERT_TEXT: usize = 4000;

pub const BLOCKED_MESSAGES_INTERFACE_NAME: &str = "protoncord.blocked_messages";
pub const BLOCKED_MESSAGES_INTERFACE_VERSION: u32 = 1;
/// Enables blocked/ignored message filtering in the chat timeline and notifications.
pub const BLOCKED_ACTIVE: u32 = 1;
/// Also hide messages from ignored users.
pub const BLOCKED_HIDE_IGNORED: u32 = 2;
/// Suppress new message notifications and unreads for blocked/ignored users even
/// when their messages remain collapsed rather than completely hidden.
pub const BLOCKED_DISABLE_NOTIFICATIONS: u32 = 4;
/// Allow messages sent by AutoMod (type 24) to bypass filtering.
pub const BLOCKED_ALLOW_AUTOMOD: u32 = 8;
/// Also hide replies to blocked or ignored users.
pub const BLOCKED_HIDE_REPLIES: u32 = 16;
/// If set, hide suppressed users by default and collapse `override_users`.
/// If unset, collapse suppressed users by default and hide `override_users`.
pub const BLOCKED_DEFAULT_HIDE: u32 = 32;
/// Bitmask of all flags defined in `protoncord.blocked_messages` v1.
pub const BLOCKED_KNOWN_FLAGS: u32 = BLOCKED_ACTIVE
    | BLOCKED_HIDE_IGNORED
    | BLOCKED_DISABLE_NOTIFICATIONS
    | BLOCKED_ALLOW_AUTOMOD
    | BLOCKED_HIDE_REPLIES
    | BLOCKED_DEFAULT_HIDE;

pub type TranslateFn = unsafe extern "C" fn(*mut c_void, PcOp, PcStr) -> Status;
pub type SetTranslatorFn =
    unsafe extern "C" fn(*mut c_void, Option<TranslateFn>, *mut c_void) -> Status;
pub type TranslationActiveFn = unsafe extern "C" fn(*mut c_void, PcOp) -> Status;
pub type FinishTranslationFn = unsafe extern "C" fn(*mut c_void, PcOp, PcStr) -> Status;
pub type HideQuestBarFn = unsafe extern "C" fn(*mut c_void, u8) -> Status;
pub type QuestRequestFn = unsafe extern "C" fn(*mut c_void, PcId, PcStr, PcStr, PcStr, *mut u32, *const TextSinkV1) -> Status;
pub type QuestPublishFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
pub type QuestNotifyFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr, PcStr, u32) -> Status;
pub type SpotifyConfigureFn = unsafe extern "C" fn(*mut c_void, u32) -> Status;
/// Called with each message the user sends or edits, before it leaves:
/// `(user, account, channel, message, body, sink)`. `message` is the edited
/// message's ID, 0 for a new one; `body` is the JSON object Phoenix is about
/// to send. Returns `SEND_PASS`, or `SEND_REPLACE` having written the JSON
/// object to send instead.
pub type SendHookFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type SendSetHookFn = unsafe extern "C" fn(*mut c_void, Option<SendHookFn>, *mut c_void) -> Status;
/// `(context, channel, text)`: types one line of text into the message box
/// of the conversation Phoenix shows. Since ABI 1.9.
pub type SendInsertTextFn = unsafe extern "C" fn(*mut c_void, u64, PcStr) -> Status;
pub type SendSetAheadFn = unsafe extern "C" fn(*mut c_void, u8) -> Status;
pub type RequestsSetRulesFn = unsafe extern "C" fn(*mut c_void, *const RequestRuleV1, usize) -> Status;
pub type RequestsSetFlagsFn = unsafe extern "C" fn(*mut c_void, u32) -> Status;
pub type BlockedMessagesConfigureFn =
    unsafe extern "C" fn(*mut c_void, u32, *const PcId, usize) -> Status;

#[repr(C)]
pub struct TranslationApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub set_handler: SetTranslatorFn,
    pub active: TranslationActiveFn,
    pub finish: FinishTranslationFn,
}

#[repr(C)]
pub struct QuestsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub hide_bar: HideQuestBarFn,
    pub account: MessagingAccountFn,
    pub request: QuestRequestFn,
    pub configure: QuestPublishFn,
    pub publish: QuestPublishFn,
    pub notify: QuestNotifyFn,
}

#[repr(C)]
pub struct SpotifyApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets this plugin's `SPOTIFY_*` flags; the host removes them on unload.
    pub configure: SpotifyConfigureFn,
}

/// Called on a host worker thread when the user clicks one of the plugin's
/// menu items: `(user, menu, item, target)`. `menu` is the `MENU_*` kind,
/// `item` the item's ID and `target` a JSON object describing what the menu
/// was opened on.
pub type MenuClickFn = unsafe extern "C" fn(*mut c_void, u32, PcStr, PcStr);
pub type MenusSetItemsFn = unsafe extern "C" fn(*mut c_void, *const MenuItemV1, usize) -> Status;
pub type MenusSetHandlerFn = unsafe extern "C" fn(*mut c_void, Option<MenuClickFn>, *mut c_void) -> Status;

/// One item a plugin adds to Phoenix's menus.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MenuItemV1 {
    pub struct_size: u32,
    /// The `MENU_*` kind of menu it is added to.
    pub menu: u32,
    /// `MENU_ITEM_*` flags.
    pub flags: u32,
    /// The `MENU_ICON_*` beside it. A host that does not know the icon
    /// shows none.
    pub icon: u32,
    /// Passed back on a click: 1 to 64 printable ASCII characters.
    pub id: PcStr,
    /// What the menu shows: 1 to 64 characters.
    pub label: PcStr,
}

#[repr(C)]
pub struct MenusApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Replaces this plugin's items (at most `MAX_MENU_ITEMS`); none removes
    /// them, as does unloading.
    pub set_items: MenusSetItemsFn,
    /// Sets, or with `None` removes, the handler told about clicks.
    pub set_handler: MenusSetHandlerFn,
}

#[repr(C)]
pub struct SendApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's send hook; unloading
    /// removes it.
    pub set_hook: SendSetHookFn,
    /// Types text into the message box. Hosts before ABI 1.9 end the table
    /// before it: check `struct_size`.
    pub insert_text: SendInsertTextFn,
    /// Asks, with 1, that the send hook be called ahead of each new message
    /// too, or with 0 no longer. Appended to the 1.9 table: check
    /// `struct_size`.
    pub set_ahead: SendSetAheadFn,
}

/// One rule for the requests Discord itself makes to its API.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RequestRuleV1 {
    pub struct_size: u32,
    /// `REQUEST_EMPTY` or `REQUEST_STOP`.
    pub action: u32,
    /// The API path it applies to, such as `/science` or
    /// `/channels/*/typing`: `*` is any one segment, and the whole path must
    /// match. The query is ignored.
    pub route: PcStr,
}

#[repr(C)]
pub struct RequestsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Replaces this plugin's rules (at most `MAX_REQUEST_RULES`); none
    /// removes them, as does unloading.
    pub set_rules: RequestsSetRulesFn,
    /// Replaces this plugin's `REQUESTS_*` flags; unloading removes them.
    /// `PC_UNSUPPORTED` when this Phoenix build cannot do what a flag asks.
    pub set_flags: RequestsSetFlagsFn,
}

#[repr(C)]
pub struct BlockedMessagesApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Replaces this plugin's `BLOCKED_*` flags and override user ID list;
    /// passing `flags == 0` or unloading removes the plugin's filter.
    pub configure: BlockedMessagesConfigureFn,
}

impl Host {
    pub fn menus(self) -> Result<Menus, Status> {
        let table = self.lookup::<MenusApiV1>(MENUS_INTERFACE_NAME, MENUS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<MenusApiV1>()
                && (*table).version >= MENUS_INTERFACE_VERSION
                && (&raw const (*table).set_items).cast::<Option<MenusSetItemsFn>>().read().is_some()
                && (&raw const (*table).set_handler).cast::<Option<MenusSetHandlerFn>>().read().is_some()
        };
        valid.then_some(Menus { table }).ok_or(INCOMPATIBLE_ABI)
    }

    pub fn requests(self) -> Result<Requests, Status> {
        let table = self.lookup::<RequestsApiV1>(REQUESTS_INTERFACE_NAME, REQUESTS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<RequestsApiV1>()
                && (*table).version >= REQUESTS_INTERFACE_VERSION
                && (&raw const (*table).set_rules).cast::<Option<RequestsSetRulesFn>>().read().is_some()
                && (&raw const (*table).set_flags).cast::<Option<RequestsSetFlagsFn>>().read().is_some()
        };
        valid.then_some(Requests { table }).ok_or(INCOMPATIBLE_ABI)
    }

    pub fn send_hooks(self) -> Result<SendHooks, Status> {
        let table = self.lookup::<SendApiV1>(SEND_INTERFACE_NAME, SEND_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= std::mem::offset_of!(SendApiV1, insert_text)
                && (*table).version >= SEND_INTERFACE_VERSION
                && (&raw const (*table).set_hook).cast::<Option<SendSetHookFn>>().read().is_some()
        };
        valid.then_some(SendHooks { table }).ok_or(INCOMPATIBLE_ABI)
    }

    pub fn blocked_messages(self) -> Result<BlockedMessages, Status> {
        let table = self.lookup::<BlockedMessagesApiV1>(
            BLOCKED_MESSAGES_INTERFACE_NAME,
            BLOCKED_MESSAGES_INTERFACE_VERSION,
        )?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<BlockedMessagesApiV1>()
                && (*table).version >= BLOCKED_MESSAGES_INTERFACE_VERSION
                && (&raw const (*table).configure)
                    .cast::<Option<BlockedMessagesConfigureFn>>()
                    .read()
                    .is_some()
        };
        valid
            .then_some(BlockedMessages { table })
            .ok_or(INCOMPATIBLE_ABI)
    }

    pub fn spotify(self) -> Result<Spotify, Status> {
        let table =
            self.lookup::<SpotifyApiV1>(SPOTIFY_INTERFACE_NAME, SPOTIFY_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<SpotifyApiV1>()
                && (*table).version >= SPOTIFY_INTERFACE_VERSION
                && (&raw const (*table).configure)
                    .cast::<Option<SpotifyConfigureFn>>()
                    .read()
                    .is_some()
        };
        valid.then_some(Spotify { table }).ok_or(INCOMPATIBLE_ABI)
    }

    pub fn translation(self) -> Result<Translation, Status> {
        let table = self
            .lookup::<TranslationApiV1>(TRANSLATION_INTERFACE_NAME, EXTENSION_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<TranslationApiV1>()
                && (*table).version >= EXTENSION_INTERFACE_VERSION
                && (&raw const (*table).set_handler)
                    .cast::<Option<SetTranslatorFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).active)
                    .cast::<Option<TranslationActiveFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).finish)
                    .cast::<Option<FinishTranslationFn>>()
                    .read()
                    .is_some()
        };
        valid
            .then_some(Translation { table })
            .ok_or(INCOMPATIBLE_ABI)
    }

    pub fn quests(self) -> Result<Quests, Status> {
        let table =
            self.lookup::<QuestsApiV1>(QUESTS_INTERFACE_NAME, QUESTS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<QuestsApiV1>()
                && (*table).version >= QUESTS_INTERFACE_VERSION
                && (&raw const (*table).hide_bar)
                    .cast::<Option<HideQuestBarFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).account).cast::<Option<MessagingAccountFn>>().read().is_some()
                && (&raw const (*table).request).cast::<Option<QuestRequestFn>>().read().is_some()
                && (&raw const (*table).configure).cast::<Option<QuestPublishFn>>().read().is_some()
                && (&raw const (*table).publish).cast::<Option<QuestPublishFn>>().read().is_some()
                && (&raw const (*table).notify).cast::<Option<QuestNotifyFn>>().read().is_some()
        };
        valid.then_some(Quests { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Translation {
    table: *const TranslationApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Translation {}
unsafe impl Sync for Translation {}

impl Translation {
    /// Registers a message menu handler. Copy the text and enqueue work before
    /// returning from this UI-thread callback.
    /// # Safety
    /// `user` must remain valid for the lifetime of the registration and its
    /// in-flight callbacks. `handler` must catch panics and return a status.
    pub unsafe fn set_raw_handler(
        self,
        handler: Option<TranslateFn>,
        user: *mut c_void,
    ) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_handler)(table.context, handler, user) })
    }

    pub fn is_active(self, request: PcOp) -> bool {
        let table = unsafe { &*self.table };
        unsafe { (table.active)(table.context, request) == OK }
    }

    /// Completes a menu request once. An empty result leaves the original visible.
    pub fn finish(self, request: PcOp, text: Option<&str>) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe {
            (table.finish)(
                table.context,
                request,
                PcStr::from_borrowed(text.unwrap_or("")),
            )
        })
    }
}

#[derive(Clone, Copy)]
pub struct Quests {
    table: *const QuestsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Quests {}
unsafe impl Sync for Quests {}

impl Quests {
    pub fn hide_bar(self, hidden: bool) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.hide_bar)(table.context, u8::from(hidden)) })
    }

    pub fn account(self) -> Option<PcId> {
        let table = unsafe { &*self.table };
        let mut account = 0;
        (unsafe { (table.account)(table.context, &raw mut account) } == OK).then_some(account)
    }

    pub fn request(self, account: PcId, method: &str, path: &str, body: &str) -> Result<(u32, String), Status> {
        let table = unsafe { &*self.table };
        let mut response = String::new();
        let mut http_status = 0;
        unsafe extern "C" fn write(context: *mut c_void, value: PcStr) {
            if let Ok(value) = unsafe { value.as_str() } {
                unsafe { &mut *context.cast::<String>() }.push_str(value);
            }
        }
        let sink = TextSinkV1 { context: (&raw mut response).cast(), write };
        status_result(unsafe { (table.request)(table.context, account, PcStr::from_borrowed(method), PcStr::from_borrowed(path), PcStr::from_borrowed(body), &raw mut http_status, &raw const sink) })?;
        Ok((http_status, response))
    }

    pub fn configure(self, json: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.configure)(table.context, PcStr::from_borrowed(json)) })
    }

    pub fn publish(self, json: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.publish)(table.context, PcStr::from_borrowed(json)) })
    }

    pub fn notify(self, title: &str, body: &str, sound: &str, volume: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.notify)(table.context, PcStr::from_borrowed(title), PcStr::from_borrowed(body), PcStr::from_borrowed(sound), volume) })
    }
}

#[derive(Clone, Copy)]
pub struct Spotify {
    table: *const SpotifyApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Spotify {}
unsafe impl Sync for Spotify {}

impl Spotify {
    /// Replaces this plugin's `SPOTIFY_*` flags.
    pub fn configure(self, flags: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.configure)(table.context, flags) })
    }
}

#[derive(Clone, Copy)]
pub struct Requests {
    table: *const RequestsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Requests {}
unsafe impl Sync for Requests {}

impl Requests {
    /// Replaces this plugin's rules: each a route, such as `/science` or
    /// `/channels/*/typing`, and `REQUEST_EMPTY` or `REQUEST_STOP`.
    pub fn set_rules(self, rules: &[(&str, u32)]) -> Result<(), Status> {
        let rules: Vec<RequestRuleV1> = rules
            .iter()
            .map(|&(route, action)| RequestRuleV1 {
                struct_size: size_of::<RequestRuleV1>() as u32,
                action,
                route: PcStr::from_borrowed(route),
            })
            .collect();
        let table = unsafe { &*self.table };
        // SAFETY: the rules and the routes they borrow live for this call.
        status_result(unsafe { (table.set_rules)(table.context, rules.as_ptr(), rules.len()) })
    }

    /// Replaces this plugin's `REQUESTS_*` flags.
    pub fn set_flags(self, flags: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_flags)(table.context, flags) })
    }
}

/// A message on its way out, as a send hook sees it.
pub struct Outgoing<'a> {
    pub account: u64,
    pub channel: u64,
    /// The edited message's ID; 0 for a new message.
    pub message: u64,
    /// The JSON object Phoenix is about to send: `content`, `flags`,
    /// `allowed_mentions`, `message_reference` and the rest.
    pub body: &'a str,
}

type BoxedSendHook = Box<dyn Fn(&Outgoing<'_>) -> Option<String> + Send + Sync>;

/// An item for [`Menus::set_items`].
#[derive(Clone, Copy, Debug)]
pub struct MenuItem<'a> {
    /// The `MENU_*` kind of menu it is added to.
    pub menu: u32,
    /// Passed back on a click.
    pub id: &'a str,
    /// What the menu shows.
    pub label: &'a str,
    /// `MENU_ITEM_*` flags.
    pub flags: u32,
    /// The `MENU_ICON_*` beside it.
    pub icon: u32,
}

/// A click on one of the plugin's menu items.
pub struct MenuClick<'a> {
    /// The `MENU_*` kind of menu.
    pub menu: u32,
    /// The item's ID.
    pub item: &'a str,
    /// What the menu was opened on, as a JSON object: for a message,
    /// `{"message": {"id", "channel_id", "author", "content", "timestamp", ...}}`.
    pub target: &'a str,
}

type BoxedMenuHandler = Box<dyn Fn(&MenuClick<'_>) + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Menus {
    table: *const MenusApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Menus {}
unsafe impl Sync for Menus {}

impl Menus {
    /// Replaces this plugin's menu items.
    pub fn set_items(self, items: &[MenuItem<'_>]) -> Result<(), Status> {
        let items: Vec<MenuItemV1> = items
            .iter()
            .map(|item| MenuItemV1 {
                struct_size: size_of::<MenuItemV1>() as u32,
                menu: item.menu,
                flags: item.flags,
                icon: item.icon,
                id: PcStr::from_borrowed(item.id),
                label: PcStr::from_borrowed(item.label),
            })
            .collect();
        let table = unsafe { &*self.table };
        // SAFETY: the items and the text they borrow live for this call.
        status_result(unsafe { (table.set_items)(table.context, items.as_ptr(), items.len()) })
    }

    /// Sets the handler told about clicks on the plugin's items. It runs on
    /// a host worker thread, so it may block, show a dialog or put text on
    /// the clipboard.
    pub fn set_handler(self, handler: impl Fn(&MenuClick<'_>) + Send + Sync + 'static) -> Result<(), Status> {
        // The handler lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedMenuHandler = Box::into_raw(Box::new(Box::new(handler)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the handler's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_handler)(table.context, Some(menu_trampoline), user.cast()) })
    }

    /// Removes the click handler.
    pub fn clear_handler(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_handler)(table.context, None, std::ptr::null_mut()) })
    }
}

unsafe extern "C" fn menu_trampoline(user: *mut c_void, menu: u32, item: PcStr, target: PcStr) {
    let _ = catch_boundary(|| {
        // SAFETY: `user` is the handler `Menus::set_handler` registered; the
        // text is lent for this call.
        let handler = unsafe { &*user.cast::<BoxedMenuHandler>() };
        let (Ok(item), Ok(target)) = (unsafe { item.as_str() }, unsafe { target.as_str() }) else { return };
        handler(&MenuClick { menu, item, target });
    });
}

#[derive(Clone, Copy)]
pub struct SendHooks {
    table: *const SendApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for SendHooks {}
unsafe impl Sync for SendHooks {}

impl SendHooks {
    /// Sets this plugin's send hook: given each message on its way out, it
    /// returns the JSON object to send instead, or `None` to leave it. The
    /// host keeps the message's `nonce` as Phoenix set it. It runs while
    /// Phoenix waits to send, so it must be quick; a hook that cannot be,
    /// since it asks the network, asks to be called ahead
    /// ([`Self::ask_ahead`]).
    pub fn set(self, hook: impl Fn(&Outgoing<'_>) -> Option<String> + Send + Sync + 'static) -> Result<(), Status> {
        // The hook lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedSendHook = Box::into_raw(Box::new(Box::new(hook)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the hook's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_hook)(table.context, Some(send_trampoline), user.cast()) })
    }

    /// Removes this plugin's send hook.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_hook)(table.context, None, std::ptr::null_mut()) })
    }

    /// Types `text`, one line, into the message box of `channel`, at its
    /// cursor, as typing it would. Phoenix must be showing that
    /// conversation, and the user must have clicked something of the
    /// plugin's in the last five seconds. `UNSUPPORTED` on hosts before ABI
    /// 1.9.
    pub fn insert_text(self, channel: u64, text: &str) -> Result<(), Status> {
        // SAFETY: the validated table outlives the plugin; the field is read
        // only when the table holds it.
        unsafe {
            if ((*self.table).struct_size as usize) < std::mem::offset_of!(SendApiV1, set_ahead) {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            status_result((table.insert_text)(table.context, channel, PcStr::from_borrowed(text)))
        }
    }

    /// Asks that the hook be called ahead of each new message as well:
    /// once more, before Phoenix starts to send it and on a thread nothing
    /// waits for, with a body that holds only the message's `content`.
    /// What the hook answers then is dropped. A hook that remembers what it
    /// worked out for a text answers the call that counts at once, and
    /// Discord is not kept waiting meanwhile. `UNSUPPORTED` on hosts
    /// without it, where the hook works as it did.
    pub fn ask_ahead(self, ahead: bool) -> Result<(), Status> {
        // SAFETY: the validated table outlives the plugin; the field is read
        // only when the table holds it.
        unsafe {
            if ((*self.table).struct_size as usize) < size_of::<SendApiV1>() {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            status_result((table.set_ahead)(table.context, u8::from(ahead)))
        }
    }
}

unsafe extern "C" fn send_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    body: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the hook `SendHooks::set` registered; the body
        // and sink are lent for this call.
        let hook = unsafe { &*user.cast::<BoxedSendHook>() };
        let Ok(body) = (unsafe { body.as_str() }) else { return SEND_PASS };
        let Some(replacement) = hook(&Outgoing { account, channel, message, body }) else { return SEND_PASS };
        if sink.is_null() {
            return SEND_PASS;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&replacement)) };
        SEND_REPLACE
    })
    .unwrap_or(SEND_PASS)
}

#[derive(Clone, Copy)]
pub struct BlockedMessages {
    table: *const BlockedMessagesApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for BlockedMessages {}
unsafe impl Sync for BlockedMessages {}

impl BlockedMessages {
    /// Replaces this plugin's `BLOCKED_*` flags and override user ID list.
    pub fn configure(self, flags: u32, override_users: &[PcId]) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        let ptr = if override_users.is_empty() {
            ptr::null()
        } else {
            override_users.as_ptr()
        };
        status_result(unsafe { (table.configure)(table.context, flags, ptr, override_users.len()) })
    }
}
