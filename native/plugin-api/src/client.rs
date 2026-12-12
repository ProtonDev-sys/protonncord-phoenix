//! `protoncord.client`: small changes to Discord's client, each named, that
//! do nothing until a plugin asks for them and stop when it unloads.

use super::*;

pub const CLIENT_INTERFACE_NAME: &str = "protoncord.client";
pub const CLIENT_INTERFACE_VERSION: u32 = 1;
/// The longest value a tweak takes, in bytes.
pub const MAX_TWEAK_VALUE: usize = 256;

/// F1 does not open Discord's help. Needs `discord: interface`.
pub const TWEAK_NO_F1: &str = "no-f1";
/// The window's title says the value where it says "Discord". Needs
/// `discord: interface`.
pub const TWEAK_TITLE: &str = "title";
/// Links open without asking whether to leave Discord. Needs `discord:
/// interface`.
pub const TWEAK_ALWAYS_TRUST: &str = "always-trust";
/// No unread badge on the taskbar button. Needs `discord: notifications`.
pub const TWEAK_NO_SYSTEM_BADGE: &str = "no-system-badge";
/// Discord goes idle after the value's minutes without input, 10 to 1440,
/// or never for "0". Needs `discord: interface`.
pub const TWEAK_CUSTOM_IDLE: &str = "custom-idle";
/// A DM call is not ended after a few minutes alone in it. Needs
/// `discord: interface`.
pub const TWEAK_DISABLE_CALL_IDLE: &str = "disable-call-idle";
/// Each signed-in account can be in a voice call at once: joining a call
/// on one no longer hangs up another's. Needs `discord: interface`.
pub const TWEAK_MULTI_VOICE: &str = "multi-voice";
/// Other programs cannot reach Discord through its local RPC (WebSocket
/// or `discord-ipc` pipe). Needs `discord: interface`.
pub const TWEAK_NO_RPC: &str = "no-rpc";
/// Discord tells its servers it is the value's platform: `web`, `android`,
/// `ios`, `xbox`, `playstation` or `vr`, from its next connection. Needs
/// `discord: requests`.
pub const TWEAK_PLATFORM: &str = "platform";
/// Middle-clicking a link or an image does not open it in the browser.
/// Needs `discord: interface`.
pub const TWEAK_NO_MIDDLE_CLICK_OPEN: &str = "no-middle-click-open";
/// Links to the apps the value names open in those apps instead of the
/// browser: a comma-separated list of `spotify`, `steam`, `epic`, `tidal`,
/// `itunes`, `vrcx` and `telegram`. Needs `discord: interface`.
pub const TWEAK_OPEN_IN_APP: &str = "open-in-app";
/// Notification sounds play at the value's percentage of their volume,
/// from 0 to 100. Needs `discord: notifications`.
pub const TWEAK_NOTIFICATION_VOLUME: &str = "notification-volume";
/// The DM list shows no count of pending friend requests, message
/// requests, or both: the value is `friends`, `requests`, or both separated
/// by a comma. Needs `discord: interface`.
pub const TWEAK_NO_PENDING_COUNT: &str = "no-pending-count";
/// Images in chat load at full resolution (`full`: at most 2000 by 1200
/// pixels' worth, scaled down beyond), or attachments as their original
/// file (`original`). Needs `discord: interface`.
pub const TWEAK_IMAGE_QUALITY: &str = "image-quality";
/// YouTube embeds play without ads: the host adds a script of its own to
/// the player's view. Needs `discord: interface`.
pub const TWEAK_YOUTUBE_ADBLOCK: &str = "youtube-adblock";
/// Pasting a link over selected text in the message box pastes the link,
/// not a masked link. Needs `discord: interface`.
pub const TWEAK_NO_MASKED_PASTE: &str = "no-masked-paste";
/// A message over Discord's length limit goes on to the send hooks instead
/// of being refused; a hook must make it fit. Needs `messages: rewrite`.
pub const TWEAK_LONG_MESSAGES: &str = "long-messages";
/// User Settings lists Discord's staff-only pages: Experiments, Build
/// Overrides and Developer Options. Needs `discord: interface`.
pub const TWEAK_EXPERIMENTS: &str = "experiments";
/// A profile lists all of a member's roles, without the View All Roles
/// pill. Needs `discord: interface`.
pub const TWEAK_EXPAND_ROLES: &str = "expand-roles";
/// A message's hover bar shows the buttons it shows with Shift held, without
/// Shift. Needs `discord: interface`.
pub const TWEAK_SHOW_ALL_MESSAGE_BUTTONS: &str = "show-all-message-buttons";
/// A message's hover bar offers up to the value's number of quick
/// reactions, from 1 to 20, instead of three. Needs `discord: interface`.
pub const TWEAK_MORE_QUICK_REACTIONS: &str = "more-quick-reactions";

pub type ClientSetFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr) -> Status;
pub type ClientClearFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;

#[repr(C)]
pub struct ClientApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Turns the named tweak on for this plugin, or changes its value (at
    /// most `MAX_TWEAK_VALUE` bytes; tweaks without one take `""`).
    /// `NOT_FOUND` for a name the host does not know, `UNSUPPORTED` when
    /// this Phoenix build has no place to make it, `DENIED` without the
    /// permission it needs, `INVALID_ARGUMENT` for a value it does not take.
    pub set: ClientSetFn,
    /// Turns the named tweak off for this plugin. Unloading turns off all
    /// of them.
    pub clear: ClientClearFn,
}

impl Host {
    pub fn client(self) -> Result<Client, Status> {
        let table = self.lookup::<ClientApiV1>(CLIENT_INTERFACE_NAME, CLIENT_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ClientApiV1>()
                && (*table).version >= CLIENT_INTERFACE_VERSION
                && (&raw const (*table).set).cast::<Option<ClientSetFn>>().read().is_some()
                && (&raw const (*table).clear).cast::<Option<ClientClearFn>>().read().is_some()
        };
        valid.then_some(Client { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Client {
    table: *const ClientApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Client {}
unsafe impl Sync for Client {}

impl Client {
    /// Turns a tweak that takes no value on, such as `TWEAK_NO_F1`.
    pub fn on(self, tweak: &str) -> Result<(), Status> {
        self.set(tweak, "")
    }

    /// Turns a tweak on with a value, or changes its value.
    pub fn set(self, tweak: &str, value: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: both strings live for this call.
        status_result(unsafe { (table.set)(table.context, PcStr::from_borrowed(tweak), PcStr::from_borrowed(value)) })
    }

    /// Turns a tweak off.
    pub fn clear(self, tweak: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: the name lives for this call.
        status_result(unsafe { (table.clear)(table.context, PcStr::from_borrowed(tweak)) })
    }

    /// Turns a tweak on or off.
    pub fn switch(self, tweak: &str, on: bool) -> Result<(), Status> {
        if on { self.on(tweak) } else { self.clear(tweak) }
    }
}
