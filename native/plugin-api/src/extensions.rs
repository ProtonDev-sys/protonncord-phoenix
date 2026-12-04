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
