//! Stable native plugin ABI and ergonomic Rust authoring helpers.
//!
//! Only fixed-layout C-compatible values cross the DLL boundary. The ABI is
//! append-only within a major version; every table begins with a size and a
//! version.
//!
//! All SDK lifecycle shims and callback trampolines catch Rust panics (and any
//! nested panic while dropping the caught payload) so unwinding never crosses
//! the C ABI. Panic recovery requires building plugin DLLs with
//! `panic = "unwind"` (the workspace default); with `panic = "abort"`, Rust
//! aborts before reaching the boundary guard.

use std::{
    any::Any,
    ffi::c_void,
    fmt,
    mem::size_of,
    ops::{ControlFlow, Deref},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    ptr, slice, str,
    sync::atomic::{AtomicU64, Ordering, compiler_fence},
    time::Duration,
};

pub const ABI_MAJOR: u16 = 1;
mod chat;
pub use chat::*;
mod account;
pub use account::*;
mod actions;
pub use actions::*;
mod audio;
pub use audio::*;
mod uploads;
pub use uploads::*;
mod client;
pub use client::*;
mod events;
pub use events::*;
mod commands;
pub use commands::*;
mod expressions;
pub use expressions::*;
mod extensions;
pub use extensions::*;
pub mod options;
mod render;
pub use render::*;
mod header;
pub use header::*;
mod member_list;
pub use member_list::*;
mod navigation;
pub use navigation::*;
mod system;
pub use system::*;
mod theme;
pub use theme::*;
mod profiles;
pub use profiles::*;
mod presence;
pub use presence::*;
mod sound;
pub use sound::*;
mod channels;
pub use channels::*;
mod lists;
pub use lists::*;
mod overlay;
pub use overlay::*;
mod shortcuts;
pub use shortcuts::*;
mod composer;
pub use composer::*;

pub const ABI_MINOR: u16 = 9;
pub const ABI_VERSION: u32 = ((ABI_MAJOR as u32) << 16) | ABI_MINOR as u32;
pub const QUERY_SYMBOL: &[u8] = b"protoncord_plugin_query_v1\0";

pub type Status = i32;
pub const OK: Status = 0;
pub const ERROR: Status = -1;
pub const INVALID_ARGUMENT: Status = -2;
pub const UNSUPPORTED: Status = -3;
pub const DENIED: Status = -4;
pub const BUFFER_TOO_SMALL: Status = -5;
pub const NOT_FOUND: Status = -6;
pub const INCOMPATIBLE_ABI: Status = -7;
pub const INVALID_STATE: Status = -8;
pub const PLUGIN_PANICKED: Status = -9;
pub const CANCELLED: Status = -10;
pub const CONFLICT: Status = -11;
pub const TIMEOUT: Status = -12;

pub type PcId = u64;
pub type PcHandle = u64;
pub type PcOp = u64;
pub const INVALID_HANDLE: PcHandle = 0;
pub const INVALID_OP: PcOp = 0;

pub const WINDOW_INTERFACE_NAME: &str = "protoncord.window";
pub const WINDOW_INTERFACE_VERSION: u32 = 1;
pub const SETTINGS_INTERFACE_NAME: &str = "protoncord.settings";
pub const SETTINGS_INTERFACE_VERSION: u32 = 1;
pub const FEATURES_INTERFACE_NAME: &str = "protoncord.features";
pub const FEATURES_INTERFACE_VERSION: u32 = 1;
pub const TASKS_INTERFACE_NAME: &str = "protoncord.tasks";
pub const TASKS_INTERFACE_VERSION: u32 = 1;
pub const STORAGE_INTERFACE_NAME: &str = "protoncord.storage";
pub const STORAGE_INTERFACE_VERSION: u32 = 1;
pub const SECRETS_INTERFACE_NAME: &str = "protoncord.secrets";
pub const SECRETS_INTERFACE_VERSION: u32 = 1;
pub const MESSAGING_INTERFACE_NAME: &str = "protoncord.messaging";
/// Version 2 keeps the v1 layout and requires an authorized provider for
/// out-of-band session operations. Older hosts obtained a private client
/// credential for these calls, so a new plugin must refuse their table.
pub const MESSAGING_INTERFACE_VERSION: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PcStr {
    pub pointer: *const u8,
    pub length: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcStrError;

// SAFETY: PcStr is an immutable borrowed byte span. Its owner is responsible
// for keeping the bytes alive; SDK-generated descriptor strings are static.
unsafe impl Send for PcStr {}
unsafe impl Sync for PcStr {}

impl PcStr {
    pub const fn from_static(value: &'static str) -> Self {
        Self {
            pointer: value.as_ptr(),
            length: value.len(),
        }
    }

    /// Borrows `value` for the duration of a single ABI call.
    pub fn from_borrowed(value: &str) -> Self {
        Self {
            pointer: value.as_ptr(),
            length: value.len(),
        }
    }

    /// # Safety
    /// The span must be readable for `length` bytes for the returned borrow.
    pub unsafe fn as_str<'a>(self) -> Result<&'a str, PcStrError> {
        if self.pointer.is_null() && self.length != 0 {
            return Err(PcStrError);
        }
        let bytes = if self.length == 0 {
            &[]
        } else {
            // SAFETY: guaranteed by the caller.
            unsafe { slice::from_raw_parts(self.pointer, self.length) }
        };
        str::from_utf8(bytes).map_err(|_| PcStrError)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PcBytes {
    pub pointer: *const u8,
    pub length: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcBytesError;

// SAFETY: PcBytes is an immutable borrowed byte span whose owner keeps it alive
// for the duration of the ABI call.
unsafe impl Send for PcBytes {}
unsafe impl Sync for PcBytes {}

impl PcBytes {
    pub fn from_borrowed(value: &[u8]) -> Self {
        Self {
            pointer: value.as_ptr(),
            length: value.len(),
        }
    }

    /// # Safety
    /// The span must be readable for `length` bytes for the returned borrow.
    pub unsafe fn as_slice<'a>(self) -> Result<&'a [u8], PcBytesError> {
        if self.pointer.is_null() && self.length != 0 {
            return Err(PcBytesError);
        }
        if self.length == 0 {
            Ok(&[])
        } else {
            // SAFETY: guaranteed by the caller.
            Ok(unsafe { slice::from_raw_parts(self.pointer, self.length) })
        }
    }
}

pub type DropFn = unsafe extern "C" fn(*mut c_void);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogLevel(pub i32);

impl LogLevel {
    pub const TRACE: Self = Self(0);
    pub const DEBUG: Self = Self(1);
    pub const INFO: Self = Self(2);
    pub const WARN: Self = Self(3);
    pub const ERROR: Self = Self(4);
}

pub type LogFn = unsafe extern "C" fn(*mut c_void, LogLevel, PcStr);
pub type DataDirFn = unsafe extern "C" fn(*mut c_void, *mut u8, usize, *mut usize) -> Status;
pub type GetInterfaceFn =
    unsafe extern "C" fn(*mut c_void, PcStr, u32, *mut *const c_void) -> Status;

#[repr(C)]
pub struct HostApiV1 {
    pub struct_size: u32,
    pub abi_version: u32,
    pub context: *mut c_void,
    pub log: LogFn,
    pub data_dir: DataDirFn,
    pub get_interface: GetInterfaceFn,
}

pub type InitFn = unsafe extern "C" fn(*const HostApiV1, *mut *mut c_void) -> Status;
pub type StartFn = unsafe extern "C" fn(*mut c_void) -> Status;
pub type StopFn = unsafe extern "C" fn(*mut c_void) -> Status;
pub type DestroyFn = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
pub struct PluginDescriptorV1 {
    pub struct_size: u32,
    pub abi_version: u32,
    pub id: PcStr,
    pub name: PcStr,
    pub version: PcStr,
    pub capabilities: *const PcStr,
    pub capability_count: u32,
    pub flags: u32,
    pub init: InitFn,
    pub start: StartFn,
    pub stop: StopFn,
    pub destroy: DestroyFn,
}

// SAFETY: SDK descriptors are immutable and reference only static data.
unsafe impl Sync for PluginDescriptorV1 {}

pub type QueryV1 = unsafe extern "C" fn(u32) -> *const PluginDescriptorV1;

pub type WindowSetBorderColorFn = unsafe extern "C" fn(*mut c_void, u32) -> Status;
pub type WindowResetBorderColorFn = unsafe extern "C" fn(*mut c_void) -> Status;

#[repr(C)]
pub struct WindowApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub set_border_color: WindowSetBorderColorFn,
    pub reset_border_color: WindowResetBorderColorFn,
}

pub type SettingsPublishPageFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr) -> Status;

/// A line of text on a plugin's settings page.
pub const SETTINGS_ITEM_TEXT: u32 = 0;
/// A row with a button; clicking it sends the item's ID with value 0.
pub const SETTINGS_ITEM_BUTTON: u32 = 1;
/// A row with a switch; flipping it sends the item's ID with the new state.
pub const SETTINGS_ITEM_SWITCH: u32 = 2;
/// A heading that starts a group of rows, with an optional line under it.
/// Since ABI 1.6.
pub const SETTINGS_ITEM_SECTION: u32 = 3;
/// A row with a line of text the user types in it: `label` is the text it
/// starts with, and `checked` 1 makes it a secret, shown as dots and never
/// shown back (its `label` is ignored). When the user leaves it having
/// changed the text, it sends the item's ID with value 0; read the text
/// with [`Settings::input_text`]. A second line of `label` is what an empty
/// one says is typed in it. One without a title and a subtitle is as wide
/// as the page. Since ABI 1.9.
pub const SETTINGS_ITEM_INPUT: u32 = 4;
/// A row with options, one of them chosen: `label` is their names, one per
/// line ([`MAX_CHOICES`] at most), and `checked` the index of the chosen
/// one. Choosing one sends the item's ID with its index. Two or three short
/// options are buttons; more are a dropdown, searched by typing when it is
/// long. Since ABI 1.9.
pub const SETTINGS_ITEM_CHOICE: u32 = 5;
/// OR'd into a row's kind, but a heading's: it folds away under the row
/// above it, whose title opens and closes it. An earlier host of ABI 1.9
/// refuses the page.
pub const SETTINGS_ITEM_UNDER: u32 = 0x100;
/// OR'd into [`SETTINGS_ITEM_INPUT`]: Discord's search bar, whose text is
/// sent as it is typed. An earlier host of ABI 1.9 refuses the page.
pub const SETTINGS_ITEM_SEARCH: u32 = 0x200;
/// The most options a choice row has. The first hosts of ABI 1.9 took 16:
/// they refuse a page with more.
pub const MAX_CHOICES: usize = 250;

/// One row of a plugin's settings page, below its description.
#[repr(C)]
pub struct SettingsItemV1 {
    pub struct_size: u32,
    pub kind: u32,
    /// Sent back with events; ASCII, at most 64 bytes. Unused for text.
    pub id: PcStr,
    pub title: PcStr,
    pub subtitle: PcStr,
    /// A button's label, an input's text, a choice's options, and for a
    /// line of text or a switch a tag at its end; unused for a heading.
    pub label: PcStr,
    /// A switch's state; unused otherwise.
    pub checked: u8,
    pub reserved: [u8; 7],
}

/// The composer button is not shown.
pub const COMPOSER_HIDDEN: u32 = 0;
/// Shown in the default colour.
pub const COMPOSER_NEUTRAL: u32 = 1;
/// Shown as on, in the positive colour.
pub const COMPOSER_ACTIVE: u32 = 2;
/// Shown as needing attention.
pub const COMPOSER_WARNING: u32 = 3;
/// Shown as failed.
pub const COMPOSER_DANGER: u32 = 4;
/// OR'd into a state: the button is shown in DMs and group DMs only, never
/// in a server's channels. New in 1.9: an earlier 1.9 host returns
/// `UNSUPPORTED` for it, so set the state again without it.
pub const COMPOSER_DMS_ONLY: u32 = 0x100;
/// Opt into a final event when a composer menu closes or is replaced.
pub const COMPOSER_NOTIFY_CLOSE: u32 = 0x200;
pub const COMPOSER_CLOSED_EVENT_ID: &str = "composer:closed";
/// The item ID composer button clicks are sent with.
pub const COMPOSER_EVENT_ID: &str = "composer";

/// Receives a plugin's UI events on a host worker thread, never Phoenix's
/// UI thread, so it may block. `channel` is the conversation a composer
/// button was clicked in (0 for settings items); `value` is a switch's new
/// state (0 otherwise). `id` is valid for the call only.
pub type UiEventFn = unsafe extern "C" fn(user: *mut c_void, id: PcStr, channel: u64, value: u8);
pub type SettingsSetItemsFn =
    unsafe extern "C" fn(*mut c_void, *const SettingsItemV1, usize) -> Status;
pub type SettingsSetHandlerFn =
    unsafe extern "C" fn(*mut c_void, Option<UiEventFn>, *mut c_void) -> Status;
pub type SettingsSetComposerFn = unsafe extern "C" fn(*mut c_void, u64, u32, PcStr) -> Status;
pub type SettingsSetComposerIconFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
pub type SettingsInputTextFn = unsafe extern "C" fn(*mut c_void, PcStr, u64, *const TextSinkV1) -> Status;
pub type SettingsSetComposerMenuFn = unsafe extern "C" fn(
    *mut c_void,
    u64,
    PcStr,
    PcStr,
    *const SettingsItemV1,
    usize,
) -> Status;

#[repr(C)]
pub struct SettingsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub publish_page: SettingsPublishPageFn,
    /// Replaces the page's rows; the page must be published first.
    pub set_items: SettingsSetItemsFn,
    /// Sets (or, with `None`, clears) the plugin's UI event handler.
    pub set_handler: SettingsSetHandlerFn,
    /// Shows the plugin's button in the message composer of `channel` (0:
    /// every DM and group DM without a state of its own) as `state`, with
    /// `tooltip`.
    pub set_composer: SettingsSetComposerFn,
    /// Sets the menu the plugin's composer button opens in `channel`, a
    /// dialog over the conversation.
    pub set_composer_menu: SettingsSetComposerMenuFn,
    /// Gives the plugin's composer buttons one of Phoenix's icons by name,
    /// such as `Keyboard`; empty restores the lock. Since ABI 1.8: check
    /// `struct_size` first.
    pub set_composer_icon: SettingsSetComposerIconFn,
    /// Writes the text in the plugin's input row `id` (in the composer menu
    /// of `channel`, or 0 for its page) to the sink. Since ABI 1.9: check
    /// `struct_size` first.
    pub input_text: SettingsInputTextFn,
}

pub const FEATURE_KIND_INTERFACE: u32 = 1;
pub const FEATURE_KIND_SITE: u32 = 2;

pub const FEATURE_STATE_AVAILABLE: u32 = 1;
pub const FEATURE_STATE_UNAVAILABLE: u32 = 2;
pub const FEATURE_STATE_UNSUPPORTED: u32 = 3;

pub const FEATURE_INFO_VERSION: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FeatureInfoV1 {
    pub struct_size: u32,
    pub version: u32,
    pub kind: u32,
    pub state: u32,
    pub interface_version: u32,
    pub reserved: u32,
    pub name: PcStr,
    pub reason: PcStr,
}

pub type FeatureVisitorFn = unsafe extern "C" fn(*mut c_void, *const FeatureInfoV1) -> Status;
pub type FeaturesListFn =
    unsafe extern "C" fn(*mut c_void, Option<FeatureVisitorFn>, *mut c_void) -> Status;
pub type FeaturesGetFn =
    unsafe extern "C" fn(*mut c_void, PcStr, Option<FeatureVisitorFn>, *mut c_void) -> Status;

#[repr(C)]
pub struct FeaturesApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub list: FeaturesListFn,
    pub get: FeaturesGetFn,
}

pub const LANE_WORKER: u32 = 1;
pub const LANE_UI: u32 = 2;
pub const LANE_EVENTS: u32 = 3;

pub const TIMER_SPEC_VERSION: u32 = 1;

pub type TaskFn = unsafe extern "C" fn(*mut c_void, PcOp) -> Status;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TimerSpecV1 {
    pub struct_size: u32,
    pub version: u32,
    pub lane: u32,
    pub flags: u32,
    pub delay_ms: u64,
    pub interval_ms: u64,
}

pub type TasksSpawnFn = unsafe extern "C" fn(
    *mut c_void,
    u32,
    Option<TaskFn>,
    Option<DropFn>,
    *mut c_void,
    *mut PcOp,
) -> Status;
pub type TasksTimerFn = unsafe extern "C" fn(
    *mut c_void,
    *const TimerSpecV1,
    Option<TaskFn>,
    Option<DropFn>,
    *mut c_void,
    *mut PcOp,
) -> Status;
pub type TasksCancelFn = unsafe extern "C" fn(*mut c_void, PcOp) -> Status;

#[repr(C)]
pub struct TasksApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub spawn: TasksSpawnFn,
    pub timer: TasksTimerFn,
    pub cancel: TasksCancelFn,
}

pub const TX_READ: u32 = 1;
pub const TX_WRITE: u32 = 2;

pub type KeyVisitorFn = unsafe extern "C" fn(*mut c_void, PcBytes) -> Status;
pub type StorageBeginFn = unsafe extern "C" fn(*mut c_void, PcStr, u32, *mut PcHandle) -> Status;
pub type StorageGetFn =
    unsafe extern "C" fn(*mut c_void, PcHandle, PcBytes, *mut u8, usize, *mut usize) -> Status;
pub type StoragePutFn = unsafe extern "C" fn(*mut c_void, PcHandle, PcBytes, PcBytes) -> Status;
pub type StorageDeleteKeyFn = unsafe extern "C" fn(*mut c_void, PcHandle, PcBytes) -> Status;
pub type StorageListPrefixFn =
    unsafe extern "C" fn(*mut c_void, PcHandle, PcBytes, Option<KeyVisitorFn>, *mut c_void) -> Status;
pub type StorageCommitFn = unsafe extern "C" fn(*mut c_void, PcHandle) -> Status;
pub type StorageAbortFn = unsafe extern "C" fn(*mut c_void, PcHandle) -> Status;

#[repr(C)]
pub struct StorageApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub begin: StorageBeginFn,
    pub get: StorageGetFn,
    pub put: StoragePutFn,
    pub delete_key: StorageDeleteKeyFn,
    pub list_prefix: StorageListPrefixFn,
    pub commit: StorageCommitFn,
    pub abort: StorageAbortFn,
}

pub type SecretsProtectFn = unsafe extern "C" fn(
    *mut c_void,
    PcStr,
    PcBytes,
    *mut u8,
    usize,
    *mut usize,
) -> Status;
pub type SecretsUnprotectFn = unsafe extern "C" fn(
    *mut c_void,
    PcStr,
    PcBytes,
    *mut u8,
    usize,
    *mut usize,
) -> Status;

/// Receives text from a callback, possibly in several parts.
#[repr(C)]
pub struct TextSinkV1 {
    pub context: *mut c_void,
    pub write: unsafe extern "C" fn(*mut c_void, PcStr),
}

/// Receives raw bytes from a callback, possibly in several parts.
#[repr(C)]
pub struct BytesSinkV1 {
    pub context: *mut c_void,
    pub write: unsafe extern "C" fn(*mut c_void, PcBytes),
}

/// Encrypts a message the user is sending: given the account, channel and
/// text, writes the ciphertext to the sink and returns 1, or returns 0 to
/// refuse the message. Runs on the thread sending the message; it must be
/// quick and must not call back into the host's messaging interface.
pub type EncryptFn = unsafe extern "C" fn(*mut c_void, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type DecryptFn = unsafe extern "C" fn(*mut c_void, u64, PcStr, *const TextSinkV1) -> u8;
/// A hook for edits of the account's own encrypted messages, given the
/// account, channel, message and a text. It writes its answer and returns 1,
/// or returns 0. There are two (see [`MessagingSetEditorFn`]):
///
/// - The one that **opens** a message gets the envelope the message holds and
///   writes the text its editor starts with; 0 leaves the envelope there. It
///   runs on Phoenix's UI thread as the editor opens: it must be quick and
///   must not call back into the host's messaging interface.
/// - The one that **seals** an edit gets the new text and writes the
///   ciphertext that replaces the message's; 0 refuses the edit. It runs on
///   the thread sending the edit and, unlike an [`EncryptFn`], may fetch the
///   message being edited through the host's messaging interface.
pub type EditFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type ProjectFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
/// Writes plain text for one notification and returns 1, or returns 0 for
/// no preview. The IDs are the account, channel, message and author.
pub type NotificationPreviewFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
/// A file the user attached to a message, as handed to a [`SealFilesFn`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PcFileV1 {
    pub name: PcStr,
    pub mime: PcStr,
    pub data: PcBytes,
    pub spoiler: u8,
}

/// Seals a message the user sends with attachments: given the account,
/// channel, text and files, writes the PCEM envelope and then each encrypted
/// file's name to `names`, and each encrypted file to `blobs`, in order, and
/// returns 1; or returns 0 to refuse the message. It may write one file more
/// than it was given, last: the text, where it does not fit in the envelope.
/// It is also asked, with no files, for a message that the [`EncryptFn`]
/// returned 0 for, and then writes exactly that one. Runs on the thread
/// sending the message, or one of the host's while the message waits, and
/// must not call back into the host's messaging interface.
pub type SealFilesFn = unsafe extern "C" fn(
    *mut c_void,
    u64,
    u64,
    PcStr,
    *const PcFileV1,
    usize,
    *const TextSinkV1,
    *const BytesSinkV1,
) -> u8;
/// Makes the sealed copy that is sent in place of a message the user
/// forwards into a protected conversation: given the account, that
/// conversation and the forwarded message as Discord's JSON object, writes
/// the PCEM envelope and then each encrypted file's name to `names`, and
/// each encrypted file to `blobs`, in order, and returns 1; or returns 0 to
/// refuse the forward. A copy may have no files. Runs on the thread sending
/// the forward and, unlike a [`SealFilesFn`], may download the message's
/// files through the host's messaging interface.
pub type ForwardFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, PcStr, *const TextSinkV1, *const BytesSinkV1) -> u8;
/// Seals an edit that changes the files of the message as well as its text:
/// one whose new text does not fit in the envelope and goes as an encrypted
/// file, or fits again and does not. Given the account, channel, message and
/// new text, writes the PCEM envelope and then each encrypted file's name to
/// `names`, and each encrypted file to `blobs`, in order, and returns 1: the
/// message then has those files, or none, and not the ones it had. Returns 0
/// to refuse the edit. Asked for an edit that the sealing [`EditFn`] returned
/// 0 for, and runs where that does.
pub type SealEditFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1, *const BytesSinkV1) -> u8;
pub type MessagingAccountFn = unsafe extern "C" fn(*mut c_void, *mut u64) -> Status;
pub type MessagingRecipientsFn =
    unsafe extern "C" fn(*mut c_void, u64, *mut u8, *mut u64, usize, *mut usize) -> Status;
pub type MessagingRecipientsAsFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, *mut u8, *mut u64, usize, *mut usize) -> Status;
pub type MessagingSetProtectedFn = unsafe extern "C" fn(*mut c_void, u64, u64, u8) -> Status;
pub type MessagingIsProtectedFn = unsafe extern "C" fn(*mut c_void, u64, u64, *mut u8) -> Status;
pub type MessagingSetEncryptorFn =
    unsafe extern "C" fn(*mut c_void, Option<EncryptFn>, *mut c_void) -> Status;
pub type MessagingPostFn = unsafe extern "C" fn(*mut c_void, u64, PcStr) -> Status;
pub type MessagingPostAsFn = unsafe extern "C" fn(*mut c_void, u64, u64, PcStr) -> Status;
pub type MessagingFetchFn = unsafe extern "C" fn(*mut c_void, u64, u64, *const TextSinkV1) -> Status;
pub type MessagingRevealFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr) -> Status;
pub type MessagingPostFileFn =
    unsafe extern "C" fn(*mut c_void, u64, PcStr, PcStr, PcBytes) -> Status;
pub type MessagingDownloadAttachmentFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, PcStr, usize, *const BytesSinkV1) -> Status;
pub type MessagingChannelInfoFn =
    unsafe extern "C" fn(*mut c_void, u64, *const TextSinkV1) -> Status;
pub type MessagingChannelInfoAsFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, *const TextSinkV1) -> Status;
pub type MessagingSetDecryptorFn =
    unsafe extern "C" fn(*mut c_void, Option<DecryptFn>, *mut c_void) -> Status;
pub type MessagingSetProjectorFn =
    unsafe extern "C" fn(*mut c_void, Option<ProjectFn>, *mut c_void) -> Status;
pub type MessagingSetNotificationPreviewFn =
    unsafe extern "C" fn(*mut c_void, Option<NotificationPreviewFn>, *mut c_void) -> Status;
pub type MessagingServeMediaFn = unsafe extern "C" fn(
    *mut c_void,
    u64,
    u64,
    usize,
    PcStr,
    PcStr,
    PcBytes,
    *const TextSinkV1,
) -> Status;
pub type MessagingSetFileSealerFn =
    unsafe extern "C" fn(*mut c_void, Option<SealFilesFn>, *mut c_void) -> Status;
pub type MessagingInvalidateProjectionsFn = unsafe extern "C" fn(*mut c_void) -> Status;
/// Registers the hooks for edits: the one that opens a message, which may be
/// absent, and the one that seals an edit. No sealing hook clears both.
pub type MessagingSetEditorFn =
    unsafe extern "C" fn(*mut c_void, Option<EditFn>, Option<EditFn>, *mut c_void) -> Status;
pub type MessagingSetForwarderFn =
    unsafe extern "C" fn(*mut c_void, Option<ForwardFn>, *mut c_void) -> Status;
/// Fetches an attachment from Discord's CDN and opens it in the host: an
/// AES-256-GCM ciphertext of exactly `size` bytes with its tag at the end,
/// opened with the 32-byte key, 12-byte nonce and associated data given.
/// The plaintext stays in the host; the sink is given the handle that names
/// it (`u64`, little-endian), the SHA-256 of the ciphertext, the
/// plaintext's length (`u64`, little-endian) and its first `prefix` bytes.
pub type MessagingOpenSealedFn = unsafe extern "C" fn(
    *mut c_void,
    u64,
    u64,
    PcStr,
    usize,
    PcBytes,
    PcBytes,
    PcBytes,
    usize,
    *const BytesSinkV1,
) -> Status;
/// Serves what an opened handle holds, from `offset` on, on the host's
/// loopback media server as file `index` of `message`, and writes
/// `{"url", "width", "height"}`. The handle is used up.
pub type MessagingServeOpenedFn =
    unsafe extern "C" fn(*mut c_void, u64, u64, usize, usize, PcStr, PcStr, *const TextSinkV1) -> Status;
/// Drops what an opened handle holds, unserved.
pub type MessagingDiscardOpenedFn = unsafe extern "C" fn(*mut c_void, u64) -> Status;
/// Asks for one message's row to be projected again. The row keeps what it
/// shows until the new projection is ready.
pub type MessagingReprojectFn = unsafe extern "C" fn(*mut c_void, u64, u64) -> Status;
/// Writes the attachments of a message whose row the projector was asked
/// for, as Phoenix holds them: a JSON array of `{"id", "filename", "size",
/// "url"}`, as Discord writes a message's. Nothing is asked of Discord.
/// `NOT_FOUND` for a message whose row was not drawn, or long ago.
pub type MessagingAttachmentsFn = unsafe extern "C" fn(*mut c_void, u64, u64, *const TextSinkV1) -> Status;
/// Registers what seals a message's files before the message is sent.
///
/// - The [`SealFilesFn`] is called once the user has added files to a
///   message in a protected conversation, with an empty text. Where a file
///   sealer writes the envelope it writes a number of its own for the sealed
///   files, in decimal and not 0. The host uploads them meanwhile. It runs
///   on a thread of the host's, may be called again with other files before
///   the message is sent, and says nothing to the user when it returns 0.
/// - The [`EditFn`] is called when the message is sent with exactly those
///   files, with the files' number in the message's place and the text. It
///   writes the message's envelope, or returns 0, and the files are then
///   sealed anew by the file sealer. It runs where a [`SealFilesFn`] does.
///
/// Both or neither are given.
pub type MessagingSetFilePreparerFn =
    unsafe extern "C" fn(*mut c_void, Option<SealFilesFn>, Option<EditFn>, *mut c_void) -> Status;

/// Registers what seals edits that change a message's files.
pub type MessagingSetEditSealerFn =
    unsafe extern "C" fn(*mut c_void, Option<SealEditFn>, *mut c_void) -> Status;

/// Messaging table with the original v1 C layout. The SDK checks the
/// advertised session contract version before exposing any callback.
#[repr(C)]
pub struct MessagingApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub account: MessagingAccountFn,
    pub recipients: MessagingRecipientsFn,
    pub set_protected: MessagingSetProtectedFn,
    pub is_protected: MessagingIsProtectedFn,
    pub set_encryptor: MessagingSetEncryptorFn,
    pub post: MessagingPostFn,
    pub fetch: MessagingFetchFn,
    pub reveal: MessagingRevealFn,
    pub post_file: MessagingPostFileFn,
    pub download_attachment: MessagingDownloadAttachmentFn,
    pub channel_info: MessagingChannelInfoFn,
    pub set_decryptor: MessagingSetDecryptorFn,
    pub set_projector: MessagingSetProjectorFn,
    pub serve_media: MessagingServeMediaFn,
    pub set_file_sealer: MessagingSetFileSealerFn,
    pub invalidate_projections: MessagingInvalidateProjectionsFn,
    pub set_editor: MessagingSetEditorFn,
    /// Appended to the 1.9 table: check `struct_size` first.
    pub set_forwarder: MessagingSetForwarderFn,
    /// Appended after `set_forwarder`: check `struct_size` first.
    pub open_sealed: MessagingOpenSealedFn,
    pub serve_opened: MessagingServeOpenedFn,
    pub discard_opened: MessagingDiscardOpenedFn,
    pub reproject: MessagingReprojectFn,
    /// Appended after `reproject`. Check `struct_size` first.
    pub set_notification_preview: MessagingSetNotificationPreviewFn,
    /// `recipients`, `channel_info` and `post` as the account given first.
    /// Appended after `set_notification_preview`: check `struct_size` first.
    pub recipients_as: MessagingRecipientsAsFn,
    pub channel_info_as: MessagingChannelInfoAsFn,
    pub post_as: MessagingPostAsFn,
    /// Appended after `post_as`: check `struct_size` first.
    pub attachments: MessagingAttachmentsFn,
    pub set_file_preparer: MessagingSetFilePreparerFn,
    pub set_edit_sealer: MessagingSetEditSealerFn,
}

#[repr(C)]
pub struct SecretsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub protect: SecretsProtectFn,
    pub unprotect: SecretsUnprotectFn,
}

/// Runs `call` inside a panic boundary and disposes of any caught panic
/// payload under a second boundary so a panicking payload `Drop` cannot
/// unwind across `extern "C"` and abort the host process.
///
/// Requires `panic = "unwind"` (the workspace default).
fn catch_boundary<T>(call: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(value) => Some(value),
        Err(payload) => {
            dispose_panic_payload(payload);
            None
        }
    }
}

fn dispose_panic_payload(payload: Box<dyn Any + Send>) {
    if let Err(nested) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
        std::mem::forget(nested);
    }
}

#[derive(Clone, Copy)]
pub struct Host {
    api: *const HostApiV1,
}

// SAFETY: the host guarantees HostApiV1 and its context outlive the plugin
// instance and that all host table methods are thread-safe.
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

impl Host {
    /// # Safety
    /// `api` must be readable for at least its `struct_size` prefix (4 bytes)
    /// and, when valid, remain live for the plugin instance's lifetime.
    pub unsafe fn from_raw(api: *const HostApiV1) -> Result<Self, Status> {
        if api.is_null() || !api.is_aligned() {
            return Err(INVALID_ARGUMENT);
        }
        // SAFETY: read only `struct_size` before assuming the full table exists.
        let struct_size = unsafe { (&raw const (*api).struct_size).read() };
        if struct_size < size_of::<HostApiV1>() as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        // SAFETY: `struct_size` covers the full `HostApiV1` layout; read
        // function pointers as nullable `Option<fn>` before forming `&HostApiV1`.
        let (abi_version, has_fns) = unsafe {
            let abi_version = (&raw const (*api).abi_version).read();
            let has_fns = (&raw const (*api).log).cast::<Option<LogFn>>().read().is_some()
                && (&raw const (*api).data_dir)
                    .cast::<Option<DataDirFn>>()
                    .read()
                    .is_some()
                && (&raw const (*api).get_interface)
                    .cast::<Option<GetInterfaceFn>>()
                    .read()
                    .is_some();
            (abi_version, has_fns)
        };
        if abi_version >> 16 != ABI_MAJOR as u32 || !has_fns {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Self { api })
    }

    fn api(self) -> &'static HostApiV1 {
        // SAFETY: validated by from_raw; the host API outlives the plugin.
        unsafe { &*self.api }
    }

    fn lookup<T>(self, name: &'static str, minimum_version: u32) -> Result<*const T, Status> {
        let mut table = ptr::null();
        // SAFETY: the ABI table and output slot are valid for this call.
        status_result(unsafe {
            (self.api().get_interface)(
                self.api().context,
                PcStr::from_static(name),
                minimum_version,
                &mut table,
            )
        })?;
        let typed = table.cast::<T>();
        if typed.is_null() || !typed.is_aligned() {
            return Err(ERROR);
        }
        Ok(typed)
    }

    pub fn log(self, level: LogLevel, message: &str) {
        let message = PcStr::from_borrowed(message);
        // SAFETY: the API and borrowed string are valid for this call.
        unsafe { (self.api().log)(self.api().context, level, message) };
    }

    pub fn data_dir(self) -> Result<PathBuf, Status> {
        let bytes = read_buffer(|output, capacity, required| {
            // SAFETY: the host API and output pointers are valid for this call.
            unsafe { (self.api().data_dir)(self.api().context, output, capacity, required) }
        })?;
        let path = String::from_utf8(bytes).map_err(|_| ERROR)?;
        Ok(PathBuf::from(path))
    }

    pub fn window(self) -> Result<Window, Status> {
        let table = self.lookup::<WindowApiV1>(WINDOW_INTERFACE_NAME, WINDOW_INTERFACE_VERSION)?;
        // SAFETY: read `struct_size` prefix first, then validate version and fn pointers.
        let struct_size = unsafe { (&raw const (*table).struct_size).read() };
        if struct_size < size_of::<WindowApiV1>() as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        let valid = unsafe {
            (&raw const (*table).version).read() >= WINDOW_INTERFACE_VERSION
                && (&raw const (*table).set_border_color)
                    .cast::<Option<WindowSetBorderColorFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).reset_border_color)
                    .cast::<Option<WindowResetBorderColorFn>>()
                    .read()
                    .is_some()
        };
        if !valid {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Window { table })
    }

    pub fn settings(self) -> Result<Settings, Status> {
        let table =
            self.lookup::<SettingsApiV1>(SETTINGS_INTERFACE_NAME, SETTINGS_INTERFACE_VERSION)?;
        // SAFETY: read `struct_size` prefix first, then validate version and fn pointers.
        let struct_size = unsafe { (&raw const (*table).struct_size).read() };
        // Hosts before ABI 1.8 end the table before `set_composer_icon`.
        if struct_size < std::mem::offset_of!(SettingsApiV1, set_composer_icon) as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        let valid = unsafe {
            (&raw const (*table).version).read() >= SETTINGS_INTERFACE_VERSION
                && (&raw const (*table).publish_page)
                    .cast::<Option<SettingsPublishPageFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_items)
                    .cast::<Option<SettingsSetItemsFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_handler)
                    .cast::<Option<SettingsSetHandlerFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_composer)
                    .cast::<Option<SettingsSetComposerFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_composer_menu)
                    .cast::<Option<SettingsSetComposerMenuFn>>()
                    .read()
                    .is_some()
        };
        if !valid {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Settings { table })
    }

    pub fn features(self) -> Result<Features, Status> {
        let table =
            self.lookup::<FeaturesApiV1>(FEATURES_INTERFACE_NAME, FEATURES_INTERFACE_VERSION)?;
        // SAFETY: read `struct_size` prefix first, then validate version and fn pointers.
        let struct_size = unsafe { (&raw const (*table).struct_size).read() };
        if struct_size < size_of::<FeaturesApiV1>() as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        let valid = unsafe {
            (&raw const (*table).version).read() >= FEATURES_INTERFACE_VERSION
                && (&raw const (*table).list)
                    .cast::<Option<FeaturesListFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).get)
                    .cast::<Option<FeaturesGetFn>>()
                    .read()
                    .is_some()
        };
        if !valid {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Features { table })
    }

    pub fn tasks(self) -> Result<Tasks, Status> {
        let table = self.lookup::<TasksApiV1>(TASKS_INTERFACE_NAME, TASKS_INTERFACE_VERSION)?;
        // SAFETY: read `struct_size` prefix first, then validate version and fn pointers.
        let struct_size = unsafe { (&raw const (*table).struct_size).read() };
        if struct_size < size_of::<TasksApiV1>() as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        let valid = unsafe {
            (&raw const (*table).version).read() >= TASKS_INTERFACE_VERSION
                && (&raw const (*table).spawn)
                    .cast::<Option<TasksSpawnFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).timer)
                    .cast::<Option<TasksTimerFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).cancel)
                    .cast::<Option<TasksCancelFn>>()
                    .read()
                    .is_some()
        };
        if !valid {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Tasks { table })
    }

    pub fn storage(self) -> Result<Storage, Status> {
        let table =
            self.lookup::<StorageApiV1>(STORAGE_INTERFACE_NAME, STORAGE_INTERFACE_VERSION)?;
        // SAFETY: read `struct_size` prefix first, then validate version and fn pointers.
        let struct_size = unsafe { (&raw const (*table).struct_size).read() };
        if struct_size < size_of::<StorageApiV1>() as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        let valid = unsafe {
            (&raw const (*table).version).read() >= STORAGE_INTERFACE_VERSION
                && (&raw const (*table).begin)
                    .cast::<Option<StorageBeginFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).get)
                    .cast::<Option<StorageGetFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).put)
                    .cast::<Option<StoragePutFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).delete_key)
                    .cast::<Option<StorageDeleteKeyFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).list_prefix)
                    .cast::<Option<StorageListPrefixFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).commit)
                    .cast::<Option<StorageCommitFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).abort)
                    .cast::<Option<StorageAbortFn>>()
                    .read()
                    .is_some()
        };
        if !valid {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Storage { table })
    }

    pub fn messaging(self) -> Result<Messaging, Status> {
        let table =
            self.lookup::<MessagingApiV1>(MESSAGING_INTERFACE_NAME, MESSAGING_INTERFACE_VERSION)?;
        // SAFETY: read the `struct_size` prefix first, then validate version and fn pointers.
        let struct_size = unsafe { (&raw const (*table).struct_size).read() };
        // Hosts before forwards end the table before `set_forwarder`.
        if (struct_size as usize) < std::mem::offset_of!(MessagingApiV1, set_forwarder) {
            return Err(INCOMPATIBLE_ABI);
        }
        let valid = unsafe {
            (&raw const (*table).version).read() >= MESSAGING_INTERFACE_VERSION
                && (&raw const (*table).account)
                    .cast::<Option<MessagingAccountFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).recipients)
                    .cast::<Option<MessagingRecipientsFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_protected)
                    .cast::<Option<MessagingSetProtectedFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).is_protected)
                    .cast::<Option<MessagingIsProtectedFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_encryptor)
                    .cast::<Option<MessagingSetEncryptorFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).post)
                    .cast::<Option<MessagingPostFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).fetch)
                    .cast::<Option<MessagingFetchFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).reveal)
                    .cast::<Option<MessagingRevealFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).post_file)
                    .cast::<Option<MessagingPostFileFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).download_attachment)
                    .cast::<Option<MessagingDownloadAttachmentFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).channel_info)
                    .cast::<Option<MessagingChannelInfoFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_decryptor)
                    .cast::<Option<MessagingSetDecryptorFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_projector)
                    .cast::<Option<MessagingSetProjectorFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).serve_media)
                    .cast::<Option<MessagingServeMediaFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_file_sealer)
                    .cast::<Option<MessagingSetFileSealerFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).invalidate_projections)
                    .cast::<Option<MessagingInvalidateProjectionsFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).set_editor)
                    .cast::<Option<MessagingSetEditorFn>>()
                    .read()
                    .is_some()
        };
        if !valid {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Messaging { table })
    }

    pub fn secrets(self) -> Result<Secrets, Status> {
        let table =
            self.lookup::<SecretsApiV1>(SECRETS_INTERFACE_NAME, SECRETS_INTERFACE_VERSION)?;
        // SAFETY: read `struct_size` prefix first, then validate version and fn pointers.
        let struct_size = unsafe { (&raw const (*table).struct_size).read() };
        if struct_size < size_of::<SecretsApiV1>() as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        let valid = unsafe {
            (&raw const (*table).version).read() >= SECRETS_INTERFACE_VERSION
                && (&raw const (*table).protect)
                    .cast::<Option<SecretsProtectFn>>()
                    .read()
                    .is_some()
                && (&raw const (*table).unprotect)
                    .cast::<Option<SecretsUnprotectFn>>()
                    .read()
                    .is_some()
        };
        if !valid {
            return Err(INCOMPATIBLE_ABI);
        }
        Ok(Secrets { table })
    }
}

#[derive(Clone, Copy)]
pub struct Window {
    table: *const WindowApiV1,
}

// SAFETY: interface table outlives the plugin and is thread-safe.
unsafe impl Send for Window {}
unsafe impl Sync for Window {}

impl Window {
    fn table(self) -> &'static WindowApiV1 {
        // SAFETY: created only after a successful host interface lookup.
        unsafe { &*self.table }
    }

    pub fn set_border_color(self, red: u8, green: u8, blue: u8) -> Result<(), Status> {
        let color = u32::from_le_bytes([red, green, blue, 0]);
        // SAFETY: context and function belong to this interface table.
        status_result(unsafe { (self.table().set_border_color)(self.table().context, color) })
    }

    pub fn reset_border_color(self) -> Result<(), Status> {
        // SAFETY: context and function belong to this interface table.
        status_result(unsafe { (self.table().reset_border_color)(self.table().context) })
    }
}

#[derive(Clone, Copy)]
pub struct Settings {
    table: *const SettingsApiV1,
}

// SAFETY: interface table outlives the plugin and is thread-safe.
unsafe impl Send for Settings {}
unsafe impl Sync for Settings {}

impl Settings {
    /// Publish or replace this plugin's settings page. The host copies both
    /// strings and exposes the page only after successful plugin activation.
    pub fn publish_page(self, title: &str, description: &str) -> Result<(), Status> {
        // SAFETY: the validated interface outlives the plugin. The strings
        // are readable until the call returns.
        unsafe {
            let table = &*self.table;
            status_result((table.publish_page)(
                table.context,
                PcStr::from_borrowed(title),
                PcStr::from_borrowed(description),
            ))
        }
    }

    /// Replaces the rows below the page's description.
    pub fn set_items(self, items: &[SettingsItem<'_>]) -> Result<(), Status> {
        self.set_rows(&items.iter().map(|item| SettingsRow { item: *item, tag: "", under: false }).collect::<Vec<_>>())
    }

    /// Replaces the rows below the page's description, some of them with a
    /// tag or folded away under the row above. A host that knows neither
    /// refuses a page with a row that folds, and leaves tags out.
    pub fn set_rows(self, rows: &[SettingsRow<'_>]) -> Result<(), Status> {
        // The rows point into the labels, which stay where they are on the
        // heap while the vector holding them lives.
        let (raw, _labels) = encode_settings_rows(rows);
        // SAFETY: the validated interface outlives the plugin; the rows and
        // their strings are readable until the call returns.
        unsafe {
            let table = &*self.table;
            status_result((table.set_items)(table.context, raw.as_ptr(), raw.len()))
        }
    }

    /// Sets the plugin's UI event handler, or clears it with `None`.
    ///
    /// # Safety
    /// `user` must stay valid for `handler` until it is replaced, cleared or
    /// the plugin is stopped, and `handler` must be callable from any thread.
    pub unsafe fn set_handler(
        self,
        handler: Option<UiEventFn>,
        user: *mut c_void,
    ) -> Result<(), Status> {
        // SAFETY: the validated interface outlives the plugin.
        unsafe {
            let table = &*self.table;
            status_result((table.set_handler)(table.context, handler, user))
        }
    }

    /// Shows the plugin's composer button in `channel` (0: every
    /// conversation without a state of its own) as one of the `COMPOSER_*`
    /// states, with `tooltip`. A state with [`COMPOSER_DMS_ONLY`] is not
    /// shown in a server's channels.
    pub fn set_composer(self, channel: u64, state: u32, tooltip: &str) -> Result<(), Status> {
        // SAFETY: the validated interface outlives the plugin; the tooltip
        // is readable until the call returns.
        unsafe {
            let table = &*self.table;
            status_result((table.set_composer)(
                table.context,
                channel,
                state,
                PcStr::from_borrowed(tooltip),
            ))
        }
    }

    /// Sets the menu the plugin's composer button opens in `channel`: a
    /// dialog over the conversation with the title and subtitle, then the
    /// rows.
    pub fn set_composer_menu(
        self,
        channel: u64,
        title: &str,
        subtitle: &str,
        items: &[SettingsItem<'_>],
    ) -> Result<(), Status> {
        // The rows point into the labels, which stay where they are on the
        // heap while the vector holding them lives.
        let rows: Vec<_> = items.iter().map(|item| SettingsRow { item: *item, tag: "", under: false }).collect();
        let (raw, _labels) = encode_settings_rows(&rows);
        // SAFETY: the validated interface outlives the plugin; the strings and
        // items remain readable until the call returns.
        unsafe {
            let table = &*self.table;
            status_result((table.set_composer_menu)(
                table.context,
                channel,
                PcStr::from_borrowed(title),
                PcStr::from_borrowed(subtitle),
                raw.as_ptr(),
                raw.len(),
            ))
        }
    }

    /// Gives the plugin's composer buttons one of Phoenix's icons by name,
    /// such as `Keyboard`; `""` restores the lock. `NOT_FOUND` when this
    /// Phoenix has no such icon, `UNSUPPORTED` on hosts before ABI 1.8.
    pub fn set_composer_icon(self, icon: &str) -> Result<(), Status> {
        // SAFETY: the validated interface outlives the plugin; the prefix up
        // to `struct_size` is readable, and the field is read only when the
        // table holds it.
        unsafe {
            let size = (&raw const (*self.table).struct_size).read() as usize;
            if size < std::mem::offset_of!(SettingsApiV1, set_composer_icon) + size_of::<usize>() {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            status_result((table.set_composer_icon)(table.context, PcStr::from_borrowed(icon)))
        }
    }

    /// The text in the input row `id`: on the plugin's page with `channel`
    /// 0, or in its composer menu for `channel`. `NOT_FOUND` when there is
    /// no such row, `UNSUPPORTED` on hosts before ABI 1.9.
    pub fn input_text(self, id: &str, channel: u64) -> Result<String, Status> {
        let mut text = String::new();
        let sink = system::text_sink(&mut text);
        // SAFETY: as in `set_composer_icon`; the sink lives for the call.
        unsafe {
            let size = (&raw const (*self.table).struct_size).read() as usize;
            if size < std::mem::offset_of!(SettingsApiV1, input_text) + size_of::<usize>() {
                return Err(UNSUPPORTED);
            }
            let table = &*self.table;
            status_result((table.input_text)(table.context, PcStr::from_borrowed(id), channel, &raw const sink))?;
        }
        Ok(text)
    }
}

fn encode_settings_rows(rows: &[SettingsRow<'_>]) -> (Vec<SettingsItemV1>, Vec<String>) {
    // A choice's names, or a field's text and hint, joined into one label,
    // kept alive with the rows.
    let line = |hint: &str| hint.replace('\n', " ");
    let joined: Vec<String> = rows
        .iter()
        .map(|row| match row.item {
            SettingsItem::Choice { options, .. } => options.join("\n"),
            SettingsItem::Field { value, hint, .. } if !hint.is_empty() => format!("{value}\n{}", line(hint)),
            SettingsItem::Field { value, .. } => value.to_owned(),
            SettingsItem::Shaped { value, hint, shape, .. } => format!("{value}\n{}\n{}", line(hint), shape.lines()),
            _ => String::new(),
        })
        .collect();
    let empty = PcStr::from_borrowed("");
    let text = |value: &str| if value.is_empty() { empty } else { PcStr::from_borrowed(value) };
    let rows = rows
        .iter()
        .zip(&joined)
        .map(|(row, joined)| {
            let tag = row.tag;
            let (kind, id, title, subtitle, label, checked) = match row.item {
                SettingsItem::Text { title, subtitle } => (SETTINGS_ITEM_TEXT, "", title, subtitle, tag, 0),
                SettingsItem::Section { title, subtitle } => (SETTINGS_ITEM_SECTION, "", title, subtitle, "", 0),
                SettingsItem::Button { id, title, subtitle, label } => (SETTINGS_ITEM_BUTTON, id, title, subtitle, label, 0),
                SettingsItem::Switch { id, title, subtitle, checked } => {
                    (SETTINGS_ITEM_SWITCH, id, title, subtitle, tag, u8::from(checked))
                }
                SettingsItem::Field { id, title, subtitle, search, .. } => {
                    (SETTINGS_ITEM_INPUT | if search { SETTINGS_ITEM_SEARCH } else { 0 }, id, title, subtitle, joined.as_str(), 0)
                }
                SettingsItem::Shaped { id, title, subtitle, .. } => (SETTINGS_ITEM_INPUT, id, title, subtitle, joined.as_str(), 0),
                SettingsItem::Input { id, title, subtitle, value, secret } => {
                    (SETTINGS_ITEM_INPUT, id, title, subtitle, if secret { "" } else { value }, u8::from(secret))
                }
                SettingsItem::Choice { id, title, subtitle, chosen, .. } => {
                    (SETTINGS_ITEM_CHOICE, id, title, subtitle, joined.as_str(), u8::try_from(chosen).unwrap_or(u8::MAX))
                }
            };
            SettingsItemV1 {
                struct_size: size_of::<SettingsItemV1>() as u32,
                kind: kind | if row.under { SETTINGS_ITEM_UNDER } else { 0 },
                id: text(id),
                title: text(title),
                subtitle: text(subtitle),
                label: text(label),
                checked,
                reserved: [0; 7],
            }
        })
        .collect();
    (rows, joined)
}

/// A row of a plugin's settings page as [`Settings::set_rows`] takes it.
#[derive(Clone, Copy, Debug)]
pub struct SettingsRow<'a> {
    pub item: SettingsItem<'a>,
    /// A few words at the end of a line of text or a switch, in a tag:
    /// how what it is about stands. Nothing on other rows.
    pub tag: &'a str,
    /// Whether it folds away under the row above it; see
    /// [`SETTINGS_ITEM_UNDER`].
    pub under: bool,
}

/// How a [`SettingsItem::Shaped`] input is set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape<'a> {
    /// By dragging: a number from `low` to `high` in steps of `step`, with
    /// `unit`, such as `%`, after it.
    Slider { low: f64, high: f64, step: f64, unit: &'a str },
    /// With a colour picker: `#rrggbb`, or nothing where it is `optional`.
    Colour { optional: bool },
    /// From a dropdown of the fonts Windows has: a family's name, or
    /// nothing, which the dropdown calls the input's hint.
    Font,
    /// By name: the IDs of who and what is picked, parted by commas. `of`
    /// says what can be: [`PEOPLE`], [`BLOCKED`], [`CHATS`], [`CHANNELS`]
    /// and [`SERVERS`], ORed together. `menu` names an item for the menu of
    /// each person, channel or server, ticked for one that is picked, which
    /// picks it or takes it off; "" for none.
    List { of: u8, menu: &'a str },
    /// As a table, a row for each entry and an empty one to add another:
    /// what each of its 1 to [`MAX_COLUMNS`] columns takes, shown where a
    /// cell is empty. Its text is the rows, parted by [`ROW_END`], each its
    /// cells parted by [`CELL_END`]; empty ones may be among them.
    Table { columns: &'a [&'a str] },
}

/// The most columns a [`Shape::Table`] has.
pub const MAX_COLUMNS: usize = 4;
/// Parts the rows of a [`Shape::Table`]'s text: ASCII's record separator.
pub const ROW_END: char = '\u{1e}';
/// Parts a row's cells: ASCII's unit separator.
pub const CELL_END: char = '\u{1f}';

/// Users, in a [`Shape::List`].
pub const PEOPLE: u8 = 1;
/// DMs and group DMs. With [`PEOPLE`], a DM is the person it is with.
pub const CHATS: u8 = 2;
/// The channels of servers.
pub const CHANNELS: u8 = 4;
pub const SERVERS: u8 = 8;
/// Of users, those the account blocked or ignored: only they are offered.
pub const BLOCKED: u8 = 16;

impl Shape<'_> {
    /// The lines of an input's label that say so, after its hint.
    fn lines(&self) -> String {
        match self {
            Self::Slider { low, high, step, unit } => format!("slider {low} {high} {step} {unit}").trim_end().to_owned(),
            Self::Colour { optional: false } => "colour".to_owned(),
            Self::Colour { optional: true } => "colour optional".to_owned(),
            Self::Font => "font".to_owned(),
            Self::List { of, menu } => {
                let words = [(PEOPLE, "people"), (BLOCKED, "blocked"), (CHATS, "chats"), (CHANNELS, "channels"), (SERVERS, "servers")];
                let words: Vec<&str> = words.iter().filter(|(kind, _)| of & kind != 0).map(|(_, word)| *word).collect();
                format!("{}\n{menu}", words.join(" ")).trim_end().to_owned()
            }
            Self::Table { columns } => format!("table {}", columns.join("|")),
        }
    }
}

/// A row of a plugin's settings page; see [`Settings::set_items`].
#[derive(Clone, Copy, Debug)]
pub enum SettingsItem<'a> {
    Text {
        title: &'a str,
        subtitle: &'a str,
    },
    /// A heading: the rows after it, up to the next one, are shown as one
    /// group under it.
    Section {
        title: &'a str,
        subtitle: &'a str,
    },
    Button {
        id: &'a str,
        title: &'a str,
        subtitle: &'a str,
        label: &'a str,
    },
    Switch {
        id: &'a str,
        title: &'a str,
        subtitle: &'a str,
        checked: bool,
    },
    /// A line of text the user types; see [`SETTINGS_ITEM_INPUT`]. Hosts
    /// before ABI 1.9 refuse a page with one.
    Input {
        id: &'a str,
        title: &'a str,
        subtitle: &'a str,
        value: &'a str,
        secret: bool,
    },
    /// An input that says what is typed in it while it is empty, and may
    /// be Discord's search bar, whose text is sent as it is typed. Without
    /// a title and a subtitle it is as wide as the page.
    Field {
        id: &'a str,
        title: &'a str,
        subtitle: &'a str,
        value: &'a str,
        hint: &'a str,
        search: bool,
    },
    /// An input that is set by hand, not typed in; see [`Shape`]. To the
    /// plugin it is one like any other: `value` is a number, a colour or
    /// IDs, and `input_text` reads what it was set to. An earlier 1.9 host
    /// refuses a page with one.
    Shaped {
        id: &'a str,
        title: &'a str,
        subtitle: &'a str,
        value: &'a str,
        hint: &'a str,
        shape: Shape<'a>,
    },
    /// Options, one chosen; see [`SETTINGS_ITEM_CHOICE`]. Hosts before ABI
    /// 1.9 refuse a page with one.
    Choice {
        id: &'a str,
        title: &'a str,
        subtitle: &'a str,
        options: &'a [&'a str],
        chosen: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureKind {
    Interface,
    Site,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureState {
    Available,
    Unavailable,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureInfo {
    pub kind: FeatureKind,
    pub state: FeatureState,
    pub interface_version: u32,
    pub name: String,
    pub reason: String,
}

impl FeatureInfo {
    unsafe fn from_raw(raw: *const FeatureInfoV1) -> Result<Self, Status> {
        if raw.is_null() || !raw.is_aligned() {
            return Err(INVALID_ARGUMENT);
        }
        // SAFETY: read `struct_size` prefix before dereferencing the full struct.
        let struct_size = unsafe { (&raw const (*raw).struct_size).read() };
        if struct_size < size_of::<FeatureInfoV1>() as u32 {
            return Err(INCOMPATIBLE_ABI);
        }
        // SAFETY: `struct_size` covers the full `FeatureInfoV1` layout.
        let raw = unsafe { &*raw };
        if raw.version < FEATURE_INFO_VERSION {
            return Err(INCOMPATIBLE_ABI);
        }
        let kind = match raw.kind {
            FEATURE_KIND_INTERFACE => FeatureKind::Interface,
            FEATURE_KIND_SITE => FeatureKind::Site,
            _ => return Err(INCOMPATIBLE_ABI),
        };
        let state = match raw.state {
            FEATURE_STATE_AVAILABLE => FeatureState::Available,
            FEATURE_STATE_UNAVAILABLE => FeatureState::Unavailable,
            FEATURE_STATE_UNSUPPORTED => FeatureState::Unsupported,
            _ => return Err(INCOMPATIBLE_ABI),
        };
        // SAFETY: the host guarantees name and reason are readable during the callback.
        let name = unsafe { raw.name.as_str() }.map_err(|_| ERROR)?.to_owned();
        // SAFETY: as above.
        let reason = unsafe { raw.reason.as_str() }
            .map_err(|_| ERROR)?
            .to_owned();
        Ok(Self {
            kind,
            state,
            interface_version: raw.interface_version,
            name,
            reason,
        })
    }
}

#[derive(Clone, Copy)]
pub struct Features {
    table: *const FeaturesApiV1,
}

// SAFETY: interface table outlives the plugin and is thread-safe.
unsafe impl Send for Features {}
unsafe impl Sync for Features {}

impl Features {
    fn table(self) -> &'static FeaturesApiV1 {
        // SAFETY: created only after a successful host interface lookup.
        unsafe { &*self.table }
    }

    /// Visits every interface and Phoenix site known to this host build.
    pub fn for_each<F: FnMut(FeatureInfo) -> ControlFlow<()>>(
        self,
        mut visitor: F,
    ) -> Result<(), Status> {
        // SAFETY: table and stack visitor live for the duration of this call.
        let status = unsafe {
            (self.table().list)(
                self.table().context,
                Some(feature_visitor_trampoline::<F>),
                (&raw mut visitor).cast(),
            )
        };
        match status {
            OK | CANCELLED => Ok(()),
            other => Err(other),
        }
    }

    /// Returns every interface and Phoenix site known to this host build.
    pub fn list(self) -> Result<Vec<FeatureInfo>, Status> {
        let mut features = Vec::new();
        self.for_each(|feature| {
            features.push(feature);
            ControlFlow::Continue(())
        })?;
        Ok(features)
    }

    /// Queries one interface or Phoenix site by name.
    pub fn get(self, name: &str) -> Result<Option<FeatureInfo>, Status> {
        fn call_get<F: FnMut(FeatureInfo) -> ControlFlow<()>>(
            table: &FeaturesApiV1,
            name: &str,
            mut visitor: F,
        ) -> Status {
            // SAFETY: table, borrowed name, and stack visitor outlive this call.
            unsafe {
                (table.get)(
                    table.context,
                    PcStr::from_borrowed(name),
                    Some(feature_visitor_trampoline::<F>),
                    (&raw mut visitor).cast(),
                )
            }
        }
        let mut found = None;
        let status = call_get(self.table(), name, |feature: FeatureInfo| {
            found = Some(feature);
            ControlFlow::Break(())
        });
        match status {
            OK | CANCELLED => Ok(found),
            NOT_FOUND => Ok(None),
            other => Err(other),
        }
    }
}

unsafe extern "C" fn feature_visitor_trampoline<F: FnMut(FeatureInfo) -> ControlFlow<()>>(
    user: *mut c_void,
    feature: *const FeatureInfoV1,
) -> Status {
    if user.is_null() || feature.is_null() {
        return INVALID_ARGUMENT;
    }
    match catch_boundary(|| {
        // SAFETY: caller passes a valid mutable reference to F and host passes a FeatureInfoV1.
        let visitor = unsafe { &mut *user.cast::<F>() };
        let info = unsafe { FeatureInfo::from_raw(feature) }?;
        Ok::<ControlFlow<()>, Status>(visitor(info))
    }) {
        Some(Ok(ControlFlow::Continue(()))) => OK,
        Some(Ok(ControlFlow::Break(()))) => CANCELLED,
        Some(Err(status)) => status,
        None => PLUGIN_PANICKED,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Worker,
    Ui,
    Events,
}

impl Lane {
    fn to_raw(self) -> u32 {
        match self {
            Self::Worker => LANE_WORKER,
            Self::Ui => LANE_UI,
            Self::Events => LANE_EVENTS,
        }
    }
}

/// Decision returned by a repeating timer callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerAction {
    Continue,
    Stop,
}

#[derive(Clone, Copy)]
pub struct Tasks {
    table: *const TasksApiV1,
}

// SAFETY: interface table outlives the plugin and is thread-safe.
unsafe impl Send for Tasks {}
unsafe impl Sync for Tasks {}

impl Tasks {
    fn table(self) -> &'static TasksApiV1 {
        // SAFETY: created only after a successful host interface lookup.
        unsafe { &*self.table }
    }

    /// Runs `work` once on the host worker lane.
    pub fn spawn<F: FnOnce() + Send + 'static>(self, work: F) -> Result<TaskHandle, Status> {
        self.spawn_on(Lane::Worker, work)
    }

    /// Runs `work` once on `lane`.
    pub fn spawn_on<F: FnOnce() + Send + 'static>(
        self,
        lane: Lane,
        work: F,
    ) -> Result<TaskHandle, Status> {
        let user = Box::into_raw(Box::new(Some(work))).cast::<c_void>();
        let mut op = INVALID_OP;
        // SAFETY: table is valid; on error the host did not take ownership of `user`.
        let status = unsafe {
            (self.table().spawn)(
                self.table().context,
                lane.to_raw(),
                Some(once_task_trampoline::<F>),
                Some(drop_box_trampoline::<Option<F>>),
                user,
                &mut op,
            )
        };
        if status != OK {
            // SAFETY: host rejected the registration, so `user` is still ours.
            drop(unsafe { Box::from_raw(user.cast::<Option<F>>()) });
            return Err(status);
        }
        Ok(TaskHandle {
            table: self.table,
            op: AtomicU64::new(op),
        })
    }

    /// Runs `work` once on the worker lane after `delay`.
    pub fn after<F: FnOnce() + Send + 'static>(
        self,
        delay: Duration,
        work: F,
    ) -> Result<TaskHandle, Status> {
        let delay_ms = u64::try_from(delay.as_millis()).map_err(|_| INVALID_ARGUMENT)?;
        let spec = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms,
            interval_ms: 0,
        };
        let user = Box::into_raw(Box::new(Some(work))).cast::<c_void>();
        let mut op = INVALID_OP;
        // SAFETY: spec and output live for this call; on error we reclaim `user`.
        let status = unsafe {
            (self.table().timer)(
                self.table().context,
                &spec,
                Some(once_task_trampoline::<F>),
                Some(drop_box_trampoline::<Option<F>>),
                user,
                &mut op,
            )
        };
        if status != OK {
            // SAFETY: host rejected the registration, so `user` is still ours.
            drop(unsafe { Box::from_raw(user.cast::<Option<F>>()) });
            return Err(status);
        }
        Ok(TaskHandle {
            table: self.table,
            op: AtomicU64::new(op),
        })
    }

    /// Runs `work` repeatedly on the worker lane, starting after `delay` and
    /// then waiting `interval` after each completed tick.
    pub fn every<F: FnMut() -> TimerAction + Send + 'static>(
        self,
        delay: Duration,
        interval: Duration,
        work: F,
    ) -> Result<TaskHandle, Status> {
        let delay_ms = u64::try_from(delay.as_millis()).map_err(|_| INVALID_ARGUMENT)?;
        let interval_ms = u64::try_from(interval.as_millis()).map_err(|_| INVALID_ARGUMENT)?;
        if interval_ms == 0 {
            return Err(INVALID_ARGUMENT);
        }
        let spec = TimerSpecV1 {
            struct_size: size_of::<TimerSpecV1>() as u32,
            version: TIMER_SPEC_VERSION,
            lane: LANE_WORKER,
            flags: 0,
            delay_ms,
            interval_ms,
        };
        let user = Box::into_raw(Box::new(work)).cast::<c_void>();
        let mut op = INVALID_OP;
        // SAFETY: spec and output live for this call; on error we reclaim `user`.
        let status = unsafe {
            (self.table().timer)(
                self.table().context,
                &spec,
                Some(repeat_task_trampoline::<F>),
                Some(drop_box_trampoline::<F>),
                user,
                &mut op,
            )
        };
        if status != OK {
            // SAFETY: host rejected the registration, so `user` is still ours.
            drop(unsafe { Box::from_raw(user.cast::<F>()) });
            return Err(status);
        }
        Ok(TaskHandle {
            table: self.table,
            op: AtomicU64::new(op),
        })
    }
}

/// Owner-scoped handle to a host task or timer.
///
/// Dropping the handle cancels pending execution or future repeating ticks.
/// Store it on your plugin struct, or call [`TaskHandle::detach`] to leave the
/// operation scoped to the plugin's lifetime instead.
#[must_use = "dropping a TaskHandle cancels the task or timer; store it or call detach()"]
pub struct TaskHandle {
    table: *const TasksApiV1,
    op: AtomicU64,
}

// SAFETY: table outlives the plugin instance and cancel is thread-safe.
unsafe impl Send for TaskHandle {}
unsafe impl Sync for TaskHandle {}

impl TaskHandle {
    pub fn id(&self) -> PcOp {
        self.op.load(Ordering::Acquire)
    }

    /// Cancels this task or timer. Returns `Ok(true)` if a live operation was
    /// cancelled, or `Ok(false)` if it already completed or was cancelled.
    pub fn cancel(&self) -> Result<bool, Status> {
        let op = self.op.swap(INVALID_OP, Ordering::AcqRel);
        if op == INVALID_OP {
            return Ok(false);
        }
        // SAFETY: validated table outlives the plugin.
        let status = unsafe {
            let table = &*self.table;
            (table.cancel)(table.context, op)
        };
        match status {
            OK => Ok(true),
            NOT_FOUND => Ok(false),
            other => Err(other),
        }
    }

    /// Releases this handle without cancelling the operation. The operation
    /// still belongs to this plugin instance and is cancelled on unload.
    pub fn detach(self) {
        self.op.store(INVALID_OP, Ordering::Release);
    }
}

impl Drop for TaskHandle {
    fn drop(&mut self) {
        let _ = self.cancel();
    }
}

unsafe extern "C" fn once_task_trampoline<F: FnOnce() + Send + 'static>(
    user: *mut c_void,
    _op: PcOp,
) -> Status {
    if user.is_null() {
        return INVALID_ARGUMENT;
    }
    match catch_boundary(|| {
        // SAFETY: host guarantees exclusive access until drop_box_trampoline runs.
        let slot = unsafe { &mut *user.cast::<Option<F>>() };
        if let Some(work) = slot.take() {
            work();
        }
    }) {
        Some(()) => OK,
        None => PLUGIN_PANICKED,
    }
}

unsafe extern "C" fn repeat_task_trampoline<F: FnMut() -> TimerAction + Send + 'static>(
    user: *mut c_void,
    _op: PcOp,
) -> Status {
    if user.is_null() {
        return INVALID_ARGUMENT;
    }
    match catch_boundary(|| {
        // SAFETY: host serializes ticks and guarantees exclusive access.
        let work = unsafe { &mut *user.cast::<F>() };
        work()
    }) {
        Some(TimerAction::Continue) => OK,
        Some(TimerAction::Stop) => CANCELLED,
        None => PLUGIN_PANICKED,
    }
}

unsafe extern "C" fn drop_box_trampoline<T>(user: *mut c_void) {
    if !user.is_null() {
        let _ = catch_boundary(|| {
            // SAFETY: host calls drop_user once after all callback invocations finish.
            drop(unsafe { Box::from_raw(user.cast::<T>()) });
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxMode {
    Read,
    Write,
}

impl TxMode {
    fn to_raw(self) -> u32 {
        match self {
            Self::Read => TX_READ,
            Self::Write => TX_WRITE,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Storage {
    table: *const StorageApiV1,
}

// SAFETY: interface table outlives the plugin and is thread-safe.
unsafe impl Send for Storage {}
unsafe impl Sync for Storage {}

impl Storage {
    fn table(self) -> &'static StorageApiV1 {
        // SAFETY: created only after a successful host interface lookup.
        unsafe { &*self.table }
    }

    pub fn begin(self, namespace: &str, mode: TxMode) -> Result<Transaction, Status> {
        let mut handle = INVALID_HANDLE;
        // SAFETY: table, borrowed namespace, and handle slot are valid.
        status_result(unsafe {
            (self.table().begin)(
                self.table().context,
                PcStr::from_borrowed(namespace),
                mode.to_raw(),
                &mut handle,
            )
        })?;
        if handle == INVALID_HANDLE {
            return Err(ERROR);
        }
        Ok(Transaction {
            table: self.table,
            handle,
        })
    }

    pub fn begin_read(self, namespace: &str) -> Result<Transaction, Status> {
        self.begin(namespace, TxMode::Read)
    }

    pub fn begin_write(self, namespace: &str) -> Result<Transaction, Status> {
        self.begin(namespace, TxMode::Write)
    }
}

/// Owner-scoped storage transaction handle.
///
/// Uncommitted transactions are rolled back automatically when dropped.
#[must_use = "dropping a Transaction aborts uncommitted changes; call commit() or abort()"]
pub struct Transaction {
    table: *const StorageApiV1,
    handle: PcHandle,
}

// SAFETY: storage table outlives the plugin and host operations are synchronized.
unsafe impl Send for Transaction {}

impl Transaction {
    fn table(&self) -> &'static StorageApiV1 {
        // SAFETY: created from a validated Storage interface.
        unsafe { &*self.table }
    }

    pub fn handle(&self) -> PcHandle {
        self.handle
    }

    pub fn get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>, Status> {
        let key = PcBytes::from_borrowed(key.as_ref());
        let mut required = 0usize;
        // SAFETY: null output with zero capacity queries required length.
        let first = unsafe {
            (self.table().get)(
                self.table().context,
                self.handle,
                key,
                ptr::null_mut(),
                0,
                &mut required,
            )
        };
        if first == NOT_FOUND {
            return Ok(None);
        }
        if first == OK && required == 0 {
            return Ok(Some(Vec::new()));
        }
        if first != BUFFER_TOO_SMALL && first != OK {
            return Err(first);
        }
        let mut bytes = vec![0u8; required];
        // SAFETY: buffer has the advertised capacity.
        let status = unsafe {
            (self.table().get)(
                self.table().context,
                self.handle,
                key,
                bytes.as_mut_ptr(),
                bytes.len(),
                &mut required,
            )
        };
        if status != OK || required > bytes.len() {
            return Err(if status == OK { ERROR } else { status });
        }
        bytes.truncate(required);
        Ok(Some(bytes))
    }

    pub fn put(&mut self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<(), Status> {
        // SAFETY: borrowed key and value stay alive until the call returns.
        status_result(unsafe {
            (self.table().put)(
                self.table().context,
                self.handle,
                PcBytes::from_borrowed(key.as_ref()),
                PcBytes::from_borrowed(value.as_ref()),
            )
        })
    }

    pub fn delete(&mut self, key: impl AsRef<[u8]>) -> Result<(), Status> {
        // SAFETY: borrowed key stays alive until the call returns.
        status_result(unsafe {
            (self.table().delete_key)(
                self.table().context,
                self.handle,
                PcBytes::from_borrowed(key.as_ref()),
            )
        })
    }

    pub fn for_each_prefix<F: FnMut(&[u8]) -> ControlFlow<()>>(
        &self,
        prefix: impl AsRef<[u8]>,
        mut visitor: F,
    ) -> Result<(), Status> {
        // SAFETY: table, borrowed prefix, and stack visitor live for this call.
        let status = unsafe {
            (self.table().list_prefix)(
                self.table().context,
                self.handle,
                PcBytes::from_borrowed(prefix.as_ref()),
                Some(key_visitor_trampoline::<F>),
                (&raw mut visitor).cast(),
            )
        };
        match status {
            OK | CANCELLED => Ok(()),
            other => Err(other),
        }
    }

    pub fn list_prefix(&self, prefix: impl AsRef<[u8]>) -> Result<Vec<Vec<u8>>, Status> {
        let mut keys = Vec::new();
        self.for_each_prefix(prefix, |key| {
            keys.push(key.to_vec());
            ControlFlow::Continue(())
        })?;
        Ok(keys)
    }

    pub fn commit(mut self) -> Result<(), Status> {
        let handle = std::mem::replace(&mut self.handle, INVALID_HANDLE);
        if handle == INVALID_HANDLE {
            return Err(INVALID_STATE);
        }
        // SAFETY: handle belongs to this plugin and is consumed once.
        status_result(unsafe { (self.table().commit)(self.table().context, handle) })
    }

    pub fn abort(mut self) -> Result<(), Status> {
        let handle = std::mem::replace(&mut self.handle, INVALID_HANDLE);
        if handle == INVALID_HANDLE {
            return Ok(());
        }
        // SAFETY: handle belongs to this plugin and is consumed once.
        status_result(unsafe { (self.table().abort)(self.table().context, handle) })
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        let handle = std::mem::replace(&mut self.handle, INVALID_HANDLE);
        if handle != INVALID_HANDLE {
            // SAFETY: best-effort rollback of an uncommitted transaction.
            unsafe { (self.table().abort)(self.table().context, handle) };
        }
    }
}

unsafe extern "C" fn key_visitor_trampoline<F: FnMut(&[u8]) -> ControlFlow<()>>(
    user: *mut c_void,
    key: PcBytes,
) -> Status {
    if user.is_null() {
        return INVALID_ARGUMENT;
    }
    match catch_boundary(|| {
        // SAFETY: caller provides a live F and host borrows key for this callback.
        let visitor = unsafe { &mut *user.cast::<F>() };
        let bytes = unsafe { key.as_slice() }.map_err(|_| ERROR)?;
        Ok::<ControlFlow<()>, Status>(visitor(bytes))
    }) {
        Some(Ok(ControlFlow::Continue(()))) => OK,
        Some(Ok(ControlFlow::Break(()))) => CANCELLED,
        Some(Err(status)) => status,
        None => PLUGIN_PANICKED,
    }
}

/// Sensitive bytes returned by [`Secrets::unprotect`], zeroized on drop.
#[derive(PartialEq, Eq)]
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Deref for SecretBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for SecretBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SecretBytes([redacted; {} bytes])", self.0.len())
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: every element in self.0 is writable.
            unsafe { ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

#[derive(Clone, Copy)]
pub struct Secrets {
    table: *const SecretsApiV1,
}

// SAFETY: interface table outlives the plugin and is thread-safe.
unsafe impl Send for Secrets {}
unsafe impl Sync for Secrets {}

impl Secrets {
    fn table(self) -> &'static SecretsApiV1 {
        // SAFETY: created only after a successful host interface lookup.
        unsafe { &*self.table }
    }

    /// Protects `plaintext` with Windows DPAPI for the current Windows user,
    /// bound to this plugin's ID and `purpose`.
    pub fn protect(self, purpose: &str, plaintext: &[u8]) -> Result<Vec<u8>, Status> {
        let purpose = PcStr::from_borrowed(purpose);
        let plaintext = PcBytes::from_borrowed(plaintext);
        read_buffer(|output, capacity, required| {
            // SAFETY: table and borrowed spans stay alive until the call returns.
            unsafe {
                (self.table().protect)(
                    self.table().context,
                    purpose,
                    plaintext,
                    output,
                    capacity,
                    required,
                )
            }
        })
    }

    /// Unprotects bytes previously sealed by [`Secrets::protect`] for this
    /// plugin, Windows user, and `purpose`.
    pub fn unprotect(self, purpose: &str, ciphertext: &[u8]) -> Result<SecretBytes, Status> {
        let purpose = PcStr::from_borrowed(purpose);
        let ciphertext = PcBytes::from_borrowed(ciphertext);
        let mut required = 0usize;
        // SAFETY: null buffer queries the required plaintext length.
        let first = unsafe {
            (self.table().unprotect)(
                self.table().context,
                purpose,
                ciphertext,
                ptr::null_mut(),
                0,
                &mut required,
            )
        };
        if first == OK && required == 0 {
            return Ok(SecretBytes(Vec::new()));
        }
        if first != BUFFER_TOO_SMALL && first != OK {
            return Err(first);
        }
        let mut output = SecretBytes(vec![0u8; required]);
        // SAFETY: buffer has the announced capacity and zeroizes even on error.
        let status = unsafe {
            (self.table().unprotect)(
                self.table().context,
                purpose,
                ciphertext,
                output.0.as_mut_ptr(),
                output.0.len(),
                &mut required,
            )
        };
        if status != OK || required > output.0.len() {
            return Err(if status == OK { ERROR } else { status });
        }
        output.0.truncate(required);
        Ok(output)
    }
}

fn read_buffer(
    mut call: impl FnMut(*mut u8, usize, *mut usize) -> Status,
) -> Result<Vec<u8>, Status> {
    let mut required = 0usize;
    let first = call(ptr::null_mut(), 0, &mut required);
    if first == OK && required == 0 {
        return Ok(Vec::new());
    }
    if first != BUFFER_TOO_SMALL && first != OK {
        return Err(first);
    }
    let mut bytes = vec![0u8; required];
    let status = call(bytes.as_mut_ptr(), bytes.len(), &mut required);
    if status != OK || required > bytes.len() {
        return Err(if status == OK { ERROR } else { status });
    }
    bytes.truncate(required);
    Ok(bytes)
}

fn status_result(status: Status) -> Result<(), Status> {
    if status == OK { Ok(()) } else { Err(status) }
}

pub trait Plugin: Sized + 'static {
    fn new(host: Host) -> Result<Self, Status>;
    fn start(&mut self) -> Result<(), Status>;
    fn stop(&mut self) -> Result<(), Status> {
        Ok(())
    }
}

#[doc(hidden)]
pub unsafe extern "C" fn plugin_init<P: Plugin>(
    api: *const HostApiV1,
    out: *mut *mut c_void,
) -> Status {
    if out.is_null() {
        return INVALID_ARGUMENT;
    }
    match catch_boundary(|| {
        // SAFETY: forwarded from the host ABI and validated by Host.
        let host = unsafe { Host::from_raw(api) }?;
        let plugin = P::new(host)?;
        // SAFETY: out was validated above.
        unsafe { *out = Box::into_raw(Box::new(plugin)).cast() };
        Ok::<(), Status>(())
    }) {
        Some(Ok(())) => OK,
        Some(Err(status)) => status,
        None => PLUGIN_PANICKED,
    }
}

#[doc(hidden)]
pub unsafe extern "C" fn plugin_start<P: Plugin>(instance: *mut c_void) -> Status {
    call_instance::<P>(instance, Plugin::start)
}

#[doc(hidden)]
pub unsafe extern "C" fn plugin_stop<P: Plugin>(instance: *mut c_void) -> Status {
    call_instance::<P>(instance, Plugin::stop)
}

fn call_instance<P: Plugin>(
    instance: *mut c_void,
    call: fn(&mut P) -> Result<(), Status>,
) -> Status {
    if instance.is_null() {
        return INVALID_ARGUMENT;
    }
    match catch_boundary(|| {
        // SAFETY: instance was allocated by plugin_init for this P.
        call(unsafe { &mut *instance.cast::<P>() })
    }) {
        Some(Ok(())) => OK,
        Some(Err(status)) => status,
        None => PLUGIN_PANICKED,
    }
}

#[doc(hidden)]
pub unsafe extern "C" fn plugin_destroy<P: Plugin>(instance: *mut c_void) {
    if !instance.is_null() {
        let _ = catch_boundary(|| {
            // SAFETY: instance was allocated by plugin_init and is destroyed once.
            drop(unsafe { Box::from_raw(instance.cast::<P>()) });
        });
    }
}

/// Exports the single v1 query function and lifecycle shims for a Rust plugin.
#[macro_export]
macro_rules! export_plugin {
    (
        type: $plugin:ty,
        id: $id:literal,
        name: $name:literal,
        version: $version:literal,
        capabilities: [$($capability:literal),* $(,)?]
    ) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn protoncord_plugin_query_v1(
            host_abi_version: u32,
        ) -> *const $crate::PluginDescriptorV1 {
            if host_abi_version >> 16 != $crate::ABI_MAJOR as u32 {
                return ::std::ptr::null();
            }
            static CAPABILITIES: &[$crate::PcStr] = &[
                $($crate::PcStr::from_static($capability)),*
            ];
            static DESCRIPTOR: $crate::PluginDescriptorV1 = $crate::PluginDescriptorV1 {
                struct_size: ::std::mem::size_of::<$crate::PluginDescriptorV1>() as u32,
                abi_version: $crate::ABI_VERSION,
                id: $crate::PcStr::from_static($id),
                name: $crate::PcStr::from_static($name),
                version: $crate::PcStr::from_static($version),
                capabilities: CAPABILITIES.as_ptr(),
                capability_count: CAPABILITIES.len() as u32,
                flags: 0,
                init: $crate::plugin_init::<$plugin>,
                start: $crate::plugin_start::<$plugin>,
                stop: $crate::plugin_stop::<$plugin>,
                destroy: $crate::plugin_destroy::<$plugin>,
            };
            &DESCRIPTOR
        }
    };
}

/// The most of an opened file's plaintext [`Messaging::open_sealed`] gives
/// the plugin.
pub const MAX_OPENED_PREFIX: usize = 1 << 20;

/// A file the host fetched and opened (see [`Messaging::open_sealed`]).
pub struct Opened {
    /// Names the plaintext the host holds.
    pub handle: u64,
    /// The SHA-256 of the ciphertext.
    pub digest: [u8; 32],
    /// The plaintext's length.
    pub length: usize,
    /// Its first bytes.
    pub prefix: Vec<u8>,
}

/// End-to-end encryption support: the signed-in account, conversation
/// members, the host's list of protected conversations, encrypting messages
/// as they are sent, and posting encrypted protocol messages.
#[derive(Clone, Copy)]
pub struct Messaging {
    table: *const MessagingApiV1,
}

// SAFETY: the interface table outlives the plugin and is thread-safe.
unsafe impl Send for Messaging {}
unsafe impl Sync for Messaging {}

type Encryptor = Box<dyn Fn(u64, u64, &str) -> Option<String> + Send + Sync>;
type Edit = Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;
struct Editor {
    open: Edit,
    seal: Edit,
}
type Decryptor = Box<dyn Fn(u64, &str) -> Option<String> + Send + Sync>;
type Projector = Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;
type NotificationPreview = Box<dyn Fn(u64, u64, u64, u64, &str) -> Option<String> + Send + Sync>;
type FileSealer = Box<dyn Fn(u64, u64, &str, &[FileToSeal]) -> Option<SealedFiles> + Send + Sync>;

/// The closures [`Messaging::set_file_preparer`] registers.
struct FilePreparer {
    prepare: Box<dyn Fn(u64, u64, &[FileToSeal]) -> Option<PreparedFiles> + Send + Sync>,
    finish: Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>,
}

/// A message's files, sealed before the message is sent.
pub struct PreparedFiles {
    /// The plugin's own number for them, not 0: what the message is finished
    /// with once it is sent.
    pub number: u64,
    /// Each encrypted file's name and bytes, in the order of the files.
    pub files: Vec<(String, Vec<u8>)>,
}
type Forwarder = Box<dyn Fn(u64, u64, &str) -> Option<SealedFiles> + Send + Sync>;
type EditSealer = Box<dyn Fn(u64, u64, u64, &str) -> Option<SealedFiles> + Send + Sync>;

/// A file the user attached to a message being sent.
pub struct FileToSeal<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub data: &'a [u8],
    pub spoiler: bool,
}

/// A message with attachments, sealed: the envelope to send as its text and
/// each encrypted file's name and bytes, in the order of the files given,
/// and last the text's, if it is in a file of its own.
pub struct SealedFiles {
    pub envelope: String,
    pub files: Vec<(String, Vec<u8>)>,
}

unsafe extern "C" fn project_trampoline(
    user: *mut c_void,
    channel: u64,
    message: u64,
    author: u64,
    envelope: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        let projector = unsafe { &*user.cast::<Projector>() };
        let Ok(text) = (unsafe { envelope.as_str() }) else {
            return 0;
        };
        match projector(channel, message, author, text) {
            Some(json) if !sink.is_null() => {
                let sink = unsafe { &*sink };
                unsafe { (sink.write)(sink.context, PcStr::from_borrowed(&json)) };
                1
            }
            _ => 0,
        }
    })
    .unwrap_or(0)
}

unsafe extern "C" fn notification_preview_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    author: u64,
    envelope: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: the host returns the registered user pointer and lends
        // the envelope and sink for this call.
        let preview = unsafe { &*user.cast::<NotificationPreview>() };
        let Some(sink) = (unsafe { sink.as_ref() }) else {
            return 0;
        };
        let Ok(envelope) = (unsafe { envelope.as_str() }) else {
            return 0;
        };
        let Some(text) = preview(account, channel, message, author, envelope) else {
            return 0;
        };
        // SAFETY: the text stays alive through the write.
        unsafe { (sink.write)(sink.context, PcStr::from_borrowed(&text)) };
        // It is a decrypted message: nothing of it is left once it is written.
        let mut text = text.into_bytes();
        for byte in &mut text {
            // SAFETY: every byte of the vector is writable.
            unsafe { ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
        1
    })
    .unwrap_or(0)
}

unsafe extern "C" fn forward_trampoline(
    user: *mut c_void,
    account: u64,
    destination: u64,
    source: PcStr,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    catch_boundary(|| {
        if names.is_null() || blobs.is_null() {
            return 0;
        }
        // SAFETY: `user` is the boxed forwarder registered below; the host
        // keeps the message and sinks alive for this call.
        let forwarder = unsafe { &*user.cast::<Forwarder>() };
        let Ok(source) = (unsafe { source.as_str() }) else { return 0 };
        let Some(sealed) = forwarder(account, destination, source) else { return 0 };
        // SAFETY: as above.
        unsafe { write_sealed(&sealed.envelope, &sealed.files, names, blobs) };
        1
    })
    .unwrap_or(0)
}

unsafe extern "C" fn edit_sealer_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    text: PcStr,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    catch_boundary(|| {
        if names.is_null() || blobs.is_null() {
            return 0;
        }
        // SAFETY: `user` is the boxed sealer registered below; the host keeps
        // the text and sinks alive for this call.
        unsafe {
            let sealer = &*user.cast::<EditSealer>();
            let Ok(text) = text.as_str() else { return 0 };
            let Some(sealed) = sealer(account, channel, message, text) else { return 0 };
            write_sealed(&sealed.envelope, &sealed.files, names, blobs);
        }
        1
    })
    .unwrap_or(0)
}

/// Writes a sealed message: `first`, then each file's name and bytes.
///
/// # Safety
/// Both sinks must be live for the call.
unsafe fn write_sealed(
    first: &str,
    files: &[(String, Vec<u8>)],
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        ((*names).write)((*names).context, PcStr::from_borrowed(first));
        for (name, blob) in files {
            ((*names).write)((*names).context, PcStr::from_borrowed(name));
            ((*blobs).write)((*blobs).context, PcBytes::from_borrowed(blob));
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// Lends `count` files at `files` to `seal` and writes what it answers: a
/// first text, then each sealed file's name and bytes.
///
/// # Safety
/// The files and sinks must be null or live for the call.
unsafe fn seal_lent(
    files: *const PcFileV1,
    count: usize,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
    seal: impl FnOnce(&[FileToSeal]) -> Option<(String, Vec<(String, Vec<u8>)>)>,
) -> u8 {
    if names.is_null() || blobs.is_null() || (files.is_null() && count > 0) {
        return 0;
    }
    // SAFETY: guaranteed by the caller, here and below.
    let raw = if count == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(files, count) } };
    let mut files = Vec::with_capacity(count);
    for file in raw {
        let (Ok(name), Ok(mime), Ok(data)) =
            (unsafe { file.name.as_str() }, unsafe { file.mime.as_str() }, unsafe { file.data.as_slice() })
        else {
            return 0;
        };
        files.push(FileToSeal { name, mime, data, spoiler: file.spoiler != 0 });
    }
    let Some((first, sealed)) = seal(&files) else { return 0 };
    unsafe { write_sealed(&first, &sealed, names, blobs) };
    1
}

unsafe extern "C" fn seal_files_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    text: PcStr,
    files: *const PcFileV1,
    count: usize,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the boxed sealer registered below; the host keeps
        // the text, files and sinks alive for this call.
        unsafe {
            let sealer = &*user.cast::<FileSealer>();
            let Ok(text) = text.as_str() else { return 0 };
            seal_lent(files, count, names, blobs, |files| {
                sealer(account, channel, text, files).map(|sealed| (sealed.envelope, sealed.files))
            })
        }
    })
    .unwrap_or(0)
}

unsafe extern "C" fn prepare_files_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    _: PcStr,
    files: *const PcFileV1,
    count: usize,
    names: *const TextSinkV1,
    blobs: *const BytesSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: as in `seal_files_trampoline`, with the boxed preparer.
        unsafe {
            let preparer = &*user.cast::<FilePreparer>();
            seal_lent(files, count, names, blobs, |files| {
                let prepared = (preparer.prepare)(account, channel, files)?;
                (prepared.number != 0).then(|| (prepared.number.to_string(), prepared.files))
            })
        }
    })
    .unwrap_or(0)
}

unsafe extern "C" fn finish_files_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    number: u64,
    text: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: as in `seal_files_trampoline`, with the boxed preparer.
        unsafe {
            let preparer = &*user.cast::<FilePreparer>();
            let Ok(text) = text.as_str() else { return 0 };
            if sink.is_null() {
                return 0;
            }
            let Some(envelope) = (preparer.finish)(account, channel, number, text) else { return 0 };
            ((*sink).write)((*sink).context, PcStr::from_borrowed(&envelope));
            1
        }
    })
    .unwrap_or(0)
}

unsafe extern "C" fn decrypt_trampoline(
    user: *mut c_void,
    channel_hint: u64,
    envelope: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the boxed decryptor registered below; host keeps `envelope` & `sink` alive.
        let decryptor = unsafe { &*user.cast::<Decryptor>() };
        let Ok(text) = (unsafe { envelope.as_str() }) else {
            return 0;
        };
        match decryptor(channel_hint, text) {
            Some(plaintext) if !sink.is_null() => {
                let sink = unsafe { &*sink };
                unsafe { (sink.write)(sink.context, PcStr::from_borrowed(&plaintext)) };
                1
            }
            _ => 0,
        }
    })
    .unwrap_or(0)
}

unsafe extern "C" fn encrypt_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    text: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the boxed encryptor registered below, and the
        // host keeps `text` and `sink` alive for this call.
        let encryptor = unsafe { &*user.cast::<Encryptor>() };
        let Ok(text) = (unsafe { text.as_str() }) else { return 0 };
        match encryptor(account, channel, text) {
            Some(ciphertext) if !sink.is_null() => {
                let sink = unsafe { &*sink };
                unsafe { (sink.write)(sink.context, PcStr::from_borrowed(&ciphertext)) };
                1
            }
            _ => 0,
        }
    })
    .unwrap_or(0)
}

/// Runs one of the registered editor's hooks.
///
/// # Safety
/// `user` must be the boxed editor registered below; `text` and `sink` must
/// stay valid for the call.
unsafe fn run_edit(
    hook: fn(&Editor) -> &Edit,
    user: *mut c_void,
    (account, channel, message): (u64, u64, u64),
    text: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: guaranteed by the caller.
        let editor = unsafe { &*user.cast::<Editor>() };
        let Ok(text) = (unsafe { text.as_str() }) else { return 0 };
        match hook(editor)(account, channel, message, text) {
            Some(answer) if !sink.is_null() => {
                let sink = unsafe { &*sink };
                unsafe { (sink.write)(sink.context, PcStr::from_borrowed(&answer)) };
                1
            }
            _ => 0,
        }
    })
    .unwrap_or(0)
}

unsafe extern "C" fn open_edit_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    text: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    // SAFETY: the host passes the registered `user`, and keeps `text` and
    // `sink` alive for this call.
    unsafe { run_edit(|editor| &editor.open, user, (account, channel, message), text, sink) }
}

unsafe extern "C" fn edit_trampoline(
    user: *mut c_void,
    account: u64,
    channel: u64,
    message: u64,
    text: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    // SAFETY: as above.
    unsafe { run_edit(|editor| &editor.seal, user, (account, channel, message), text, sink) }
}

/// Asks `call` for a conversation's kind and members until they fit the
/// room it is given: `(group, ids, capacity, required)`.
fn members(call: impl Fn(*mut u8, *mut u64, usize, *mut usize) -> Status) -> Result<(bool, Vec<u64>), Status> {
    let (mut group, mut required) = (0u8, 0usize);
    let mut ids = vec![0u64; 16];
    loop {
        let status = call(&mut group, ids.as_mut_ptr(), ids.len(), &mut required);
        if status == BUFFER_TOO_SMALL && required > ids.len() {
            ids.resize(required, 0);
            continue;
        }
        status_result(status)?;
        ids.truncate(required);
        return Ok((group != 0, ids));
    }
}

/// The text `call` writes to the sink it is given.
fn written(call: impl FnOnce(&TextSinkV1) -> Status) -> Result<String, Status> {
    unsafe extern "C" fn collect(context: *mut c_void, text: PcStr) {
        // SAFETY: `context` is the String below; the host keeps `text` alive
        // for this call.
        let output = unsafe { &mut *context.cast::<String>() };
        if let Ok(text) = unsafe { text.as_str() } {
            output.push_str(text);
        }
    }
    let mut output = String::new();
    let sink = TextSinkV1 { context: (&raw mut output).cast(), write: collect };
    status_result(call(&sink))?;
    Ok(output)
}

impl Messaging {
    fn table(self) -> &'static MessagingApiV1 {
        // SAFETY: created only after a successful host interface lookup.
        unsafe { &*self.table }
    }

    /// The signed-in account's user ID.
    pub fn account(self) -> Result<u64, Status> {
        let mut account = 0;
        // SAFETY: the output slot is valid for the call.
        status_result(unsafe { (self.table().account)(self.table().context, &mut account) })?;
        Ok(account)
    }

    /// Whether a DM or group DM is a group, and its members other than the
    /// account it is asked as: the one Phoenix's window shows it for, or that
    /// last reached it. With several accounts signed in, name the one meant:
    /// see [`Messaging::recipients_as`].
    pub fn recipients(self, channel: u64) -> Result<(bool, Vec<u64>), Status> {
        // SAFETY: the buffers are valid for their announced capacity.
        members(|group, ids, capacity, required| unsafe {
            (self.table().recipients)(self.table().context, channel, group, ids, capacity, required)
        })
    }

    /// Whether a DM or group DM is a group, and its members other than
    /// `account`, which must be signed in. Older hosts return `UNSUPPORTED`.
    pub fn recipients_as(self, account: u64, channel: u64) -> Result<(bool, Vec<u64>), Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, recipients_as) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the table holds the field; the buffers are valid for their
        // announced capacity.
        members(|group, ids, capacity, required| unsafe {
            (self.table().recipients_as)(self.table().context, account, channel, group, ids, capacity, required)
        })
    }

    /// Adds or removes a conversation from the host's protected list. In a
    /// protected conversation nothing but ciphertext can be sent, even if
    /// this plugin is unloaded.
    pub fn set_protected(self, account: u64, channel: u64, protected: bool) -> Result<(), Status> {
        // SAFETY: plain values.
        status_result(unsafe {
            (self.table().set_protected)(self.table().context, account, channel, protected as u8)
        })
    }

    pub fn is_protected(self, account: u64, channel: u64) -> Result<bool, Status> {
        let mut protected = 0u8;
        // SAFETY: the output slot is valid for the call.
        status_result(unsafe {
            (self.table().is_protected)(self.table().context, account, channel, &mut protected)
        })?;
        Ok(protected != 0)
    }

    /// Registers the function that encrypts messages sent to protected
    /// conversations: it gets the account, channel and text and returns the
    /// ciphertext, or `None` to refuse the message. It is leaked for the
    /// plugin's lifetime; the host drops the registration on unload.
    pub fn set_encryptor(
        self,
        encryptor: impl Fn(u64, u64, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        let boxed: Box<Encryptor> = Box::new(Box::new(encryptor));
        let user = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: the trampoline matches `EncryptFn` and `user` stays valid.
        status_result(unsafe {
            (self.table().set_encryptor)(self.table().context, Some(encrypt_trampoline), user)
        })
    }

    /// Registers the functions for edits of the account's own encrypted
    /// messages; each gets the account, channel, message and a text. Only the
    /// plugin that holds the encryptor may register them. Without them,
    /// encrypted messages cannot be edited.
    ///
    /// `open` gets the envelope a message holds and returns the text its
    /// editor starts with, or `None` to leave the envelope there. It runs on
    /// Phoenix's UI thread as the editor opens: it must be quick and must not
    /// call back into this interface.
    ///
    /// `seal` gets the new text and returns the ciphertext that replaces the
    /// message's, or `None` to refuse the edit. It runs on the thread sending
    /// the edit, and may fetch the message being edited.
    pub fn set_editor(
        self,
        open: impl Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync + 'static,
        seal: impl Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        let boxed = Box::new(Editor {
            open: Box::new(open),
            seal: Box::new(seal),
        });
        let user = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: the trampolines match `EditFn` and `user` stays valid.
        status_result(unsafe {
            (self.table().set_editor)(
                self.table().context,
                Some(open_edit_trampoline),
                Some(edit_trampoline),
                user,
            )
        })
    }

    /// Registers a fast synchronous decryptor invoked on Phoenix's markdown
    /// parse path when a PCEM envelope is encountered.
    pub fn set_decryptor(
        self,
        decryptor: impl Fn(u64, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        let boxed: Box<Decryptor> = Box::new(Box::new(decryptor));
        let user = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: trampoline matches `DecryptFn` and `user` stays valid for plugin lifetime.
        status_result(unsafe {
            (self.table().set_decryptor)(self.table().context, Some(decrypt_trampoline), user)
        })
    }

    /// Registers a background message projector invoked when Phoenix renders a
    /// PCEM message row. Return JSON `{ text, attachments, replace_attachments, flags, row_only, quote, link_previews, account }`.
    /// Set `row_only` to true for private text so it stays on the authenticated
    /// row, including captions and files. A `row_only` row may set `quote`,
    /// the message's own text, shown where that very message is quoted (a
    /// reply's header, Copy Text). Text is limited to 256 KiB. Set
    /// `link_previews` to true only when the user asked for previews: the host
    /// then sends the links in `text` to Discord's link preview service and
    /// shows the embeds it makes. Legacy `embed_urls` are ignored. Set
    /// `account` to the shown account's ID when another account signed in here
    /// would see the row otherwise: it is projected again when one is switched
    /// to.
    pub fn set_projector(
        self,
        projector: impl Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        let boxed: Box<Projector> = Box::new(Box::new(projector));
        let user = Box::into_raw(boxed).cast::<c_void>();
        status_result(unsafe {
            (self.table().set_projector)(self.table().context, Some(project_trampoline), user)
        })
    }

    /// Registers decrypted attachment bytes in the host's authenticated
    /// loopback media server and returns the `http://127.0.0.1:...` URL.
    pub fn serve_media(
        self,
        channel: u64,
        message: u64,
        index: usize,
        name: &str,
        mime: &str,
        data: &[u8],
    ) -> Result<String, Status> {
        unsafe extern "C" fn collect(context: *mut c_void, text: PcStr) {
            let output = unsafe { &mut *context.cast::<String>() };
            if let Ok(text) = unsafe { text.as_str() } {
                output.push_str(text);
            }
        }
        let mut output = String::new();
        let sink = TextSinkV1 {
            context: (&raw mut output).cast(),
            write: collect,
        };
        status_result(unsafe {
            (self.table().serve_media)(
                self.table().context,
                channel,
                message,
                index,
                PcStr::from_borrowed(name),
                PcStr::from_borrowed(mime),
                PcBytes::from_borrowed(data),
                &sink,
            )
        })?;
        Ok(output)
    }

    /// Registers the sealer for messages the user sends with attachments
    /// in a protected conversation: the files the user added in Phoenix's
    /// composer, with the message text, become one encrypted message. A text
    /// that does not fit in the envelope can be one more file, last. A
    /// message the encryptor returns `None` for is asked about here too,
    /// with no files: this either seals its text as a file or refuses it.
    pub fn set_file_sealer(
        self,
        sealer: impl Fn(u64, u64, &str, &[FileToSeal]) -> Option<SealedFiles> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        let boxed: Box<FileSealer> = Box::new(Box::new(sealer));
        let user = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: the trampoline matches `SealFilesFn` and `user` stays valid.
        status_result(unsafe {
            (self.table().set_file_sealer)(self.table().context, Some(seal_files_trampoline), user)
        })
    }

    /// Registers what seals a message's files as soon as the user has added
    /// them, so that they are uploaded by the time the message is sent:
    /// `prepare` is given the account, the channel and the files, and
    /// `finish` the account, the channel, the number `prepare` gave the
    /// files, and the message's text, for which it returns the envelope. A
    /// message whose files are not the ones prepared, or that `finish`
    /// returns `None` for, is sealed whole by the file sealer, which must be
    /// set. `UNSUPPORTED` on hosts without it.
    pub fn set_file_preparer(
        self,
        prepare: impl Fn(u64, u64, &[FileToSeal]) -> Option<PreparedFiles> + Send + Sync + 'static,
        finish: impl Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, set_file_preparer) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        let boxed = Box::new(FilePreparer { prepare: Box::new(prepare), finish: Box::new(finish) });
        let user = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: the table holds the field; the trampolines match its types
        // and `user` stays valid.
        status_result(unsafe {
            (self.table().set_file_preparer)(
                self.table().context,
                Some(prepare_files_trampoline),
                Some(finish_files_trampoline),
                user,
            )
        })
    }

    /// Registers what makes the sealed copy sent in place of a message the
    /// user forwards into a protected conversation, given the account, that
    /// conversation and the forwarded message as Discord's JSON object.
    /// Without it such forwards are refused. `UNSUPPORTED` on hosts without
    /// it, and for a plugin that does not hold the encryptor.
    pub fn set_forwarder(
        self,
        forwarder: impl Fn(u64, u64, &str) -> Option<SealedFiles> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        // SAFETY: the validated interface outlives the plugin; the prefix up
        // to `struct_size` is readable, and the field is read only when the
        // table holds it. The trampoline matches `ForwardFn` and `user`
        // stays valid.
        unsafe {
            let size = (&raw const (*self.table).struct_size).read() as usize;
            if size < std::mem::offset_of!(MessagingApiV1, set_forwarder) + size_of::<usize>() {
                return Err(UNSUPPORTED);
            }
            let boxed: Box<Forwarder> = Box::new(Box::new(forwarder));
            let user = Box::into_raw(boxed).cast::<c_void>();
            let table = &*self.table;
            status_result((table.set_forwarder)(table.context, Some(forward_trampoline), user))
        }
    }

    /// Registers what seals an edit that changes the files of the message:
    /// given the account, channel, message and new text, the message then
    /// has exactly the files returned, or none. It is asked for an edit that
    /// the editor's `seal` returned `None` for, so that a text too long for
    /// an envelope can go as a file, and one that fits again need not.
    /// `UNSUPPORTED` on hosts without it, and for a plugin without the
    /// editor.
    pub fn set_edit_sealer(
        self,
        sealer: impl Fn(u64, u64, u64, &str) -> Option<SealedFiles> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, set_edit_sealer) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        let boxed: Box<EditSealer> = Box::new(Box::new(sealer));
        let user = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: the table holds the field; the trampoline matches its type
        // and `user` stays valid.
        status_result(unsafe {
            (self.table().set_edit_sealer)(self.table().context, Some(edit_sealer_trampoline), user)
        })
    }

    /// Whether the host's table reaches `field`'s end.
    fn holds(self, end: usize) -> bool {
        // SAFETY: the validated interface outlives the plugin and its
        // `struct_size` prefix is always readable.
        let size = unsafe { (&raw const (*self.table).struct_size).read() } as usize;
        size >= end
    }

    /// Fetches the attachment `attachment` of `channel` from Discord's CDN
    /// and opens it in the host, without its bytes passing through the
    /// plugin: an AES-256-GCM ciphertext of exactly `size` bytes, its tag at
    /// the end. The plaintext stays in the host under the returned handle
    /// until [`Messaging::serve_opened`] or [`Messaging::discard_opened`];
    /// the plugin is given its first `prefix` bytes (at most
    /// [`MAX_OPENED_PREFIX`]) and the ciphertext's SHA-256. `CONFLICT` when
    /// the file was fetched but did not open under the key: it is not what
    /// was sealed, and fetching it again does not change that. `ERROR` when
    /// it could not be fetched. `UNSUPPORTED` on hosts without it.
    #[allow(clippy::too_many_arguments)]
    pub fn open_sealed(
        self,
        channel: u64,
        attachment: u64,
        url: &str,
        size: usize,
        key: &[u8; 32],
        nonce: &[u8; 12],
        aad: &[u8],
        prefix: usize,
    ) -> Result<Opened, Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, open_sealed) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        unsafe extern "C" fn collect(context: *mut c_void, data: PcBytes) {
            // SAFETY: `context` is the Vec below; the host keeps `data` alive for this call.
            let output = unsafe { &mut *context.cast::<Vec<u8>>() };
            if let Ok(bytes) = unsafe { data.as_slice() } {
                output.extend_from_slice(bytes);
            }
        }
        let mut output = Vec::new();
        let sink = BytesSinkV1 {
            context: (&raw mut output).cast(),
            write: collect,
        };
        // SAFETY: the table holds the field; borrowed arguments outlive the call.
        status_result(unsafe {
            (self.table().open_sealed)(
                self.table().context,
                channel,
                attachment,
                PcStr::from_borrowed(url),
                size,
                PcBytes::from_borrowed(key),
                PcBytes::from_borrowed(nonce),
                PcBytes::from_borrowed(aad),
                prefix,
                &sink,
            )
        })?;
        if output.len() < 48 {
            return Err(ERROR);
        }
        let handle = u64::from_le_bytes(output[..8].try_into().map_err(|_| ERROR)?);
        let digest: [u8; 32] = output[8..40].try_into().map_err(|_| ERROR)?;
        let length = u64::from_le_bytes(output[40..48].try_into().map_err(|_| ERROR)?);
        Ok(Opened {
            handle,
            digest,
            length: usize::try_from(length).map_err(|_| ERROR)?,
            prefix: output.split_off(48),
        })
    }

    /// Serves what `handle` holds, from `offset` on, as file `index` of
    /// `message` on the host's loopback media server, and returns the
    /// host's JSON `{"url", "width", "height"}`: width and height are the
    /// picture's or video's, read from the file, or `null`. Uses the handle
    /// up, whether it succeeds or not.
    pub fn serve_opened(
        self,
        handle: u64,
        message: u64,
        index: usize,
        offset: usize,
        name: &str,
        mime: &str,
    ) -> Result<String, Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, serve_opened) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        unsafe extern "C" fn collect(context: *mut c_void, text: PcStr) {
            let output = unsafe { &mut *context.cast::<String>() };
            if let Ok(text) = unsafe { text.as_str() } {
                output.push_str(text);
            }
        }
        let mut output = String::new();
        let sink = TextSinkV1 {
            context: (&raw mut output).cast(),
            write: collect,
        };
        // SAFETY: the table holds the field; borrowed arguments outlive the call.
        status_result(unsafe {
            (self.table().serve_opened)(
                self.table().context,
                handle,
                message,
                index,
                offset,
                PcStr::from_borrowed(name),
                PcStr::from_borrowed(mime),
                &sink,
            )
        })?;
        Ok(output)
    }

    /// Drops what `handle` holds without serving it.
    pub fn discard_opened(self, handle: u64) -> Result<(), Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, discard_opened) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the table holds the field.
        status_result(unsafe { (self.table().discard_opened)(self.table().context, handle) })
    }

    /// Projects one message's row again, for example once its files are
    /// open. The row keeps what it shows until the new projection is ready.
    /// `UNSUPPORTED` on hosts without it.
    pub fn reproject(self, channel: u64, message: u64) -> Result<(), Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, reproject) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the table holds the field.
        status_result(unsafe { (self.table().reproject)(self.table().context, channel, message) })
    }

    /// The attachments of a message whose row the projector was asked for,
    /// as Phoenix holds them: a JSON array of `{"id", "filename", "size",
    /// "url"}`. Nothing is asked of Discord, so it answers at once.
    /// `NOT_FOUND` for a message whose row was not drawn, or long ago;
    /// `UNSUPPORTED` on hosts without it.
    pub fn attachments(self, channel: u64, message: u64) -> Result<String, Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, attachments) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the table holds the field; the sink outlives the call.
        written(|sink| unsafe { (self.table().attachments)(self.table().context, channel, message, sink) })
    }

    /// Registers a synchronous preview for one notification. The callback
    /// receives the account, channel, message, author and encrypted envelope.
    /// Return plain text only for that message, or `None` for no preview.
    /// Use in-memory state only. Older hosts return `UNSUPPORTED`.
    pub fn set_notification_preview(
        self,
        preview: impl Fn(u64, u64, u64, u64, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Result<(), Status> {
        if !self.holds(
            std::mem::offset_of!(MessagingApiV1, set_notification_preview)
                + size_of::<MessagingSetNotificationPreviewFn>(),
        ) {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the table reaches this optional slot. Check that it was
        // filled before reading it as a function pointer.
        let register = unsafe {
            (&raw const (*self.table).set_notification_preview)
                .cast::<Option<MessagingSetNotificationPreviewFn>>()
                .read()
        }
        .ok_or(UNSUPPORTED)?;
        let boxed: Box<NotificationPreview> = Box::new(Box::new(preview));
        let user = Box::into_raw(boxed);
        // SAFETY: a successful registration keeps the callback alive for
        // the plugin's lifetime. On failure the host retains no callback.
        let status = unsafe {
            register(
                (*self.table).context,
                Some(notification_preview_trampoline),
                user.cast(),
            )
        };
        if status != OK {
            unsafe { drop(Box::from_raw(user)) };
        }
        status_result(status)
    }

    /// Clears cached projections so visible encrypted messages re-project
    /// (for example after verifying a peer key).
    pub fn invalidate_projections(self) -> Result<(), Status> {
        status_result(unsafe { (self.table().invalidate_projections)(self.table().context) })
    }

    /// The channel's JSON object from Discord's API (type, name, recipients
    /// with usernames), asked as `recipients` asks.
    pub fn channel_info(self, channel: u64) -> Result<String, Status> {
        // SAFETY: the sink outlives the call.
        written(|sink| unsafe { (self.table().channel_info)(self.table().context, channel, sink) })
    }

    /// The channel's JSON object as Discord gives it to `account`, which must
    /// be signed in: its recipients are the others. Older hosts return
    /// `UNSUPPORTED`.
    pub fn channel_info_as(self, account: u64, channel: u64) -> Result<String, Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, channel_info_as) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the table holds the field; the sink outlives the call.
        written(|sink| unsafe { (self.table().channel_info_as)(self.table().context, account, channel, sink) })
    }

    /// Up to 50 of a conversation's newest messages after `after` (0 for the
    /// newest), as Discord's JSON message array.
    pub fn fetch(self, channel: u64, after: u64) -> Result<String, Status> {
        unsafe extern "C" fn collect(context: *mut c_void, text: PcStr) {
            // SAFETY: `context` is the String below; the host keeps `text`
            // alive for this call.
            let output = unsafe { &mut *context.cast::<String>() };
            if let Ok(text) = unsafe { text.as_str() } {
                output.push_str(text);
            }
        }
        let mut output = String::new();
        let sink = TextSinkV1 {
            context: (&raw mut output).cast(),
            write: collect,
        };
        // SAFETY: the sink and its String outlive the call.
        status_result(unsafe { (self.table().fetch)(self.table().context, channel, after, &sink) })?;
        Ok(output)
    }

    /// Shows `plaintext` in Phoenix wherever the envelope text `envelope`
    /// appears.
    pub fn reveal(self, envelope: &str, plaintext: &str) -> Result<(), Status> {
        // SAFETY: both borrowed strings outlive the call.
        status_result(unsafe {
            (self.table().reveal)(
                self.table().context,
                PcStr::from_borrowed(envelope),
                PcStr::from_borrowed(plaintext),
            )
        })
    }

    /// Posts ciphertext to a conversation as the signed-in account. The
    /// host refuses anything that is not a Secure Messaging envelope.
    pub fn post(self, channel: u64, text: &str) -> Result<(), Status> {
        // SAFETY: the borrowed text outlives the call.
        status_result(unsafe {
            (self.table().post)(self.table().context, channel, PcStr::from_borrowed(text))
        })
    }

    /// Posts ciphertext to a conversation as `account`, which must be signed
    /// in: a key or an envelope is worth nothing posted by anyone else. Older
    /// hosts return `UNSUPPORTED`.
    pub fn post_as(self, account: u64, channel: u64, text: &str) -> Result<(), Status> {
        if !self.holds(std::mem::offset_of!(MessagingApiV1, post_as) + size_of::<usize>()) {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the table holds the field; the borrowed text outlives the
        // call.
        status_result(unsafe {
            (self.table().post_as)(self.table().context, account, channel, PcStr::from_borrowed(text))
        })
    }

    /// Posts one encrypted attachment: `text` is the sender's PCEM envelope
    /// for this conversation and `filename` the bundle's `pc-<id>-0.pcaf`
    /// transport name. The host reserves Discord's upload slot, PUTs `data`
    /// there without credentials and commits the message.
    pub fn post_file(
        self,
        channel: u64,
        text: &str,
        filename: &str,
        data: &[u8],
    ) -> Result<(), Status> {
        // SAFETY: borrowed slices outlive the call.
        status_result(unsafe {
            (self.table().post_file)(
                self.table().context,
                channel,
                PcStr::from_borrowed(text),
                PcStr::from_borrowed(filename),
                PcBytes::from_borrowed(data),
            )
        })
    }

    /// Downloads an attachment from Discord's CDN for `(channel, attachment_id)`,
    /// without sending account credentials, capped at `max_bytes`.
    pub fn download_attachment(
        self,
        channel: u64,
        attachment_id: u64,
        url: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Status> {
        unsafe extern "C" fn collect(context: *mut c_void, data: PcBytes) {
            // SAFETY: `context` is the Vec below; the host keeps `data` alive for this call.
            let output = unsafe { &mut *context.cast::<Vec<u8>>() };
            if let Ok(bytes) = unsafe { data.as_slice() } {
                output.extend_from_slice(bytes);
            }
        }
        let mut output = Vec::new();
        let sink = BytesSinkV1 {
            context: (&raw mut output).cast(),
            write: collect,
        };
        // SAFETY: borrowed url and sink outlive the call.
        status_result(unsafe {
            (self.table().download_attachment)(
                self.table().context,
                channel,
                attachment_id,
                PcStr::from_borrowed(url),
                max_bytes,
                &sink,
            )
        })?;
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_version_is_major_minor_packed() {
        assert_eq!(ABI_VERSION, 0x0001_0009);
    }

    #[test]
    fn calls_as_an_account_need_a_host_that_has_them() {
        // Only the size is read: every call is refused before the rest is.
        let mut raw = std::mem::MaybeUninit::<MessagingApiV1>::zeroed();
        let table = raw.as_mut_ptr();
        // SAFETY: the storage covers the entire table.
        unsafe { (&raw mut (*table).struct_size).write(std::mem::offset_of!(MessagingApiV1, recipients_as) as u32) };
        let messaging = Messaging { table };
        assert_eq!(messaging.recipients_as(1, 2), Err(UNSUPPORTED));
        assert_eq!(messaging.channel_info_as(1, 2), Err(UNSUPPORTED));
        assert_eq!(messaging.post_as(1, 2, "PCEK1:x"), Err(UNSUPPORTED));
        assert_eq!(messaging.attachments(1, 2), Err(UNSUPPORTED));
        assert_eq!(messaging.set_file_preparer(|_, _, _| None, |_, _, _, _| None), Err(UNSUPPORTED));
        assert_eq!(messaging.set_edit_sealer(|_, _, _, _| None), Err(UNSUPPORTED));
    }

    #[test]
    fn notification_previews_require_a_present_and_populated_slot() {
        unsafe extern "C" fn refuse(
            _: *mut c_void,
            _: Option<NotificationPreviewFn>,
            _: *mut c_void,
        ) -> Status {
            DENIED
        }

        // Only the size and optional slot are read. Never form a reference
        // to the other fields of this deliberately incomplete table.
        let mut raw = std::mem::MaybeUninit::<MessagingApiV1>::zeroed();
        let table = raw.as_mut_ptr();
        let messaging = Messaging { table };
        let register = || messaging.set_notification_preview(|_, _, _, _, _| None);
        let full = size_of::<MessagingApiV1>() as u32;
        let old = std::mem::offset_of!(MessagingApiV1, set_notification_preview) as u32;
        // SAFETY: the storage covers the entire table. The callback must
        // only be used once both the length and the pointer are valid.
        unsafe { (&raw mut (*table).struct_size).write(full) };
        assert_eq!(register(), Err(UNSUPPORTED));
        unsafe {
            (&raw mut (*table).set_notification_preview).write(refuse);
            (&raw mut (*table).struct_size).write(old);
        }
        assert_eq!(register(), Err(UNSUPPORTED));
        unsafe { (&raw mut (*table).struct_size).write(full) };
        assert_eq!(register(), Err(DENIED));
    }

    #[test]
    fn notification_previews_pass_the_row_identity_and_write_only_on_success() {
        unsafe extern "C" fn collect(context: *mut c_void, text: PcStr) {
            // SAFETY: the trampoline lends text to the String below.
            unsafe { (*context.cast::<String>()).push_str(text.as_str().unwrap_or_default()) };
        }
        let mut output = String::new();
        let sink = TextSinkV1 {
            context: (&raw mut output).cast(),
            write: collect,
        };
        let mut preview: NotificationPreview = Box::new(|account, channel, message, author, text| match text {
            "missing" => None,
            "panic" => panic!("preview failed"),
            _ => Some(format!("{account}/{channel}/{message}/{author} {text}")),
        });
        // SAFETY: the callback, text and sink stay live for every call.
        let mut show = |text| unsafe {
            notification_preview_trampoline((&raw mut preview).cast(), 1, 2, 3, 4, PcStr::from_static(text), &sink)
        };
        assert_eq!(show("missing"), 0);
        assert_eq!(show("panic"), 0);
        assert_eq!(show("hello"), 1);
        assert_eq!(output, "1/2/3/4 hello");
    }

    #[test]
    fn static_strings_round_trip() {
        // SAFETY: the string is static.
        assert_eq!(
            unsafe { PcStr::from_static("hello").as_str() }.unwrap(),
            "hello"
        );
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn c_abi_layout_matches_public_header() {
        assert_eq!(size_of::<PcStr>(), 16);
        assert_eq!(size_of::<PcBytes>(), 16);
        assert_eq!(size_of::<HostApiV1>(), 40);
        assert_eq!(size_of::<WindowApiV1>(), 32);
        assert_eq!(size_of::<SettingsApiV1>(), 72);
        assert_eq!(std::mem::offset_of!(SettingsApiV1, set_composer_icon), 56);
        assert_eq!(std::mem::offset_of!(SettingsApiV1, input_text), 64);
        assert_eq!(size_of::<SettingsItemV1>(), 80);
        assert_eq!(size_of::<FeatureInfoV1>(), 56);
        assert_eq!(size_of::<FeaturesApiV1>(), 32);
        assert_eq!(size_of::<TimerSpecV1>(), 32);
        assert_eq!(size_of::<TasksApiV1>(), 40);
        assert_eq!(size_of::<StorageApiV1>(), 72);
        assert_eq!(size_of::<TextSinkV1>(), 16);
        assert_eq!(size_of::<BytesSinkV1>(), 16);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, set_editor), 144);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, set_forwarder), 152);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, open_sealed), 160);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, reproject), 184);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, set_notification_preview), 192);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, recipients_as), 200);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, channel_info_as), 208);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, post_as), 216);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, attachments), 224);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, set_file_preparer), 232);
        assert_eq!(std::mem::offset_of!(MessagingApiV1, set_edit_sealer), 240);
        assert_eq!(size_of::<MessagingApiV1>(), 248);
        assert_eq!(size_of::<TranslationApiV1>(), 40);
        assert_eq!(std::mem::offset_of!(QuestsApiV1, hide_bar), 16);
        assert_eq!(std::mem::offset_of!(QuestsApiV1, account), 24);
        assert_eq!(std::mem::offset_of!(QuestsApiV1, request), 32);
        assert_eq!(std::mem::offset_of!(QuestsApiV1, configure), 40);
        assert_eq!(std::mem::offset_of!(QuestsApiV1, publish), 48);
        assert_eq!(std::mem::offset_of!(QuestsApiV1, notify), 56);
        assert_eq!(size_of::<QuestsApiV1>(), 64);
        assert_eq!(std::mem::offset_of!(SpotifyApiV1, configure), 16);
        assert_eq!(size_of::<SpotifyApiV1>(), 24);
        assert_eq!(std::mem::offset_of!(BlockedMessagesApiV1, configure), 16);
        assert_eq!(size_of::<BlockedMessagesApiV1>(), 24);
        assert_eq!(size_of::<SecretsApiV1>(), 32);
        assert_eq!(size_of::<NetRequestV1>(), 80);
        assert_eq!(size_of::<NetApiV1>(), 24);
        assert_eq!(std::mem::offset_of!(DesktopDialogV1, active), 72);
        assert_eq!(size_of::<DesktopDialogV1>(), 88);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, read_file), 56);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, protect), 64);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, unprotect), 72);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, set_clipboard_text), 80);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, open_link), 88);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, run), 96);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, end), 128);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, ask_permission), 136);
        assert_eq!(std::mem::offset_of!(DesktopApiV1, give_back), 144);
        assert_eq!(size_of::<DesktopApiV1>(), 152);
        assert_eq!(size_of::<RunRequestV1>(), 96);
        assert_eq!(RUN_REQUEST_FIRST_SIZE, 64);
        assert_eq!(RUN_REQUEST_SECOND_SIZE, 80);
        assert_eq!(std::mem::offset_of!(SendApiV1, insert_text), 24);
        assert_eq!(std::mem::offset_of!(SendApiV1, set_ahead), 32);
        assert_eq!(size_of::<SendApiV1>(), 40);
        assert_eq!(std::mem::offset_of!(MenuItemV1, id), 16);
        assert_eq!(size_of::<MenuItemV1>(), 48);
        assert_eq!(std::mem::offset_of!(MenusApiV1, set_handler), 24);
        assert_eq!(size_of::<MenusApiV1>(), 32);
        assert_eq!(std::mem::offset_of!(SecurityKeyRequestV1, relying_party), 24);
        assert_eq!(size_of::<SecurityKeyRequestV1>(), 88);
        assert_eq!(size_of::<SecurityKeyResultV1>(), 72);
        assert_eq!(std::mem::offset_of!(UsbDeviceV1, interface), 24);
        assert_eq!(size_of::<UsbDeviceV1>(), 32);
        assert_eq!(size_of::<UsbEndpointV1>(), 4);
        assert_eq!(size_of::<UsbInterfaceV1>(), 72);
        assert_eq!(std::mem::offset_of!(DevicesApiV1, usb_close), 64);
        assert_eq!(size_of::<DevicesApiV1>(), 72);
        assert_eq!(std::mem::offset_of!(RequestRuleV1, route), 8);
        assert_eq!(size_of::<RequestRuleV1>(), 24);
        assert_eq!(std::mem::offset_of!(RequestsApiV1, set_rules), 16);
        assert_eq!(std::mem::offset_of!(RequestsApiV1, set_flags), 24);
        assert_eq!(size_of::<RequestsApiV1>(), 32);
        assert_eq!(std::mem::offset_of!(ClientApiV1, set), 16);
        assert_eq!(std::mem::offset_of!(ClientApiV1, clear), 24);
        assert_eq!(size_of::<ClientApiV1>(), 32);
        assert_eq!(std::mem::offset_of!(ThemeApiV1, read), 16);
        assert_eq!(std::mem::offset_of!(ThemeApiV1, set_layer), 40);
        assert_eq!(size_of::<ThemeApiV1>(), 48);
        assert_eq!(std::mem::offset_of!(ExpressionsApiV1, set_rules), 16);
        assert_eq!(std::mem::offset_of!(ExpressionsApiV1, react), 24);
        assert_eq!(std::mem::offset_of!(ExpressionsApiV1, favorites), 32);
        assert_eq!(std::mem::offset_of!(ExpressionsApiV1, server), 40);
        assert_eq!(size_of::<ExpressionsApiV1>(), 48);
        assert_eq!(size_of::<PluginDescriptorV1>(), 104);
    }

    #[test]
    fn secret_bytes_redacts_debug_output() {
        let secret = SecretBytes(b"super-secret".to_vec());
        assert_eq!(secret.as_slice(), b"super-secret");
        let debug = format!("{secret:?}");
        assert!(!debug.contains("super-secret"));
        assert!(debug.contains("12 bytes"));
    }

    #[test]
    fn callback_trampolines_catch_panics() {
        fn panic_once() {
            panic!("boom");
        }
        let once_fn: fn() = panic_once;
        let user = Box::into_raw(Box::new(Some(once_fn))).cast::<c_void>();
        // SAFETY: user was allocated for Option<fn()>.
        let status = unsafe { once_task_trampoline::<fn()>(user, 1) };
        assert_eq!(status, PLUGIN_PANICKED);
        // SAFETY: reclaim allocation through the drop trampoline.
        unsafe { drop_box_trampoline::<Option<fn()>>(user) };

        fn panic_repeat() -> TimerAction {
            panic!("repeat boom");
        }
        let mut repeat_fn: fn() -> TimerAction = panic_repeat;
        // SAFETY: repeat_fn is a live fn() -> TimerAction.
        let status = unsafe {
            repeat_task_trampoline::<fn() -> TimerAction>((&raw mut repeat_fn).cast::<c_void>(), 2)
        };
        assert_eq!(status, PLUGIN_PANICKED);

        fn panic_key(_: &[u8]) -> ControlFlow<()> {
            panic!("key boom");
        }
        let mut key_fn: fn(&[u8]) -> ControlFlow<()> = panic_key;
        // SAFETY: key_fn is a live fn(&[u8]) -> ControlFlow<()>.
        let status = unsafe {
            key_visitor_trampoline::<fn(&[u8]) -> ControlFlow<()>>(
                (&raw mut key_fn).cast::<c_void>(),
                PcBytes::from_borrowed(b"k"),
            )
        };
        assert_eq!(status, PLUGIN_PANICKED);

        fn panic_feature(_: FeatureInfo) -> ControlFlow<()> {
            panic!("feature boom");
        }
        let mut feature_fn: fn(FeatureInfo) -> ControlFlow<()> = panic_feature;
        let raw = FeatureInfoV1 {
            struct_size: size_of::<FeatureInfoV1>() as u32,
            version: FEATURE_INFO_VERSION,
            kind: FEATURE_KIND_INTERFACE,
            state: FEATURE_STATE_AVAILABLE,
            interface_version: 1,
            reserved: 0,
            name: PcStr::from_static("protoncord.features"),
            reason: PcStr::from_static(""),
        };
        // SAFETY: feature_fn is a live fn(FeatureInfo) -> ControlFlow<()>.
        let status = unsafe {
            feature_visitor_trampoline::<fn(FeatureInfo) -> ControlFlow<()>>(
                (&raw mut feature_fn).cast::<c_void>(),
                &raw,
            )
        };
        assert_eq!(status, PLUGIN_PANICKED);
    }

    #[test]
    fn panic_payload_whose_drop_panics_is_contained_at_all_boundaries() {
        struct DropBomb(bool);
        impl Drop for DropBomb {
            fn drop(&mut self) {
                if self.0 {
                    std::panic::panic_any(DropBomb(false));
                } else {
                    panic!("nested drop bomb");
                }
            }
        }

        // once_task_trampoline
        fn bomb_once() {
            std::panic::panic_any(DropBomb(true));
        }
        let once_fn: fn() = bomb_once;
        let user = Box::into_raw(Box::new(Some(once_fn))).cast::<c_void>();
        assert_eq!(unsafe { once_task_trampoline::<fn()>(user, 1) }, PLUGIN_PANICKED);
        unsafe { drop_box_trampoline::<Option<fn()>>(user) };

        // repeat_task_trampoline
        fn bomb_repeat() -> TimerAction {
            std::panic::panic_any(DropBomb(true));
        }
        let mut repeat_fn: fn() -> TimerAction = bomb_repeat;
        assert_eq!(
            unsafe {
                repeat_task_trampoline::<fn() -> TimerAction>(
                    (&raw mut repeat_fn).cast::<c_void>(),
                    2,
                )
            },
            PLUGIN_PANICKED
        );

        // drop_box_trampoline directly dropping a panicking value
        let bomb_user = Box::into_raw(Box::new(DropBomb(true))).cast::<c_void>();
        unsafe { drop_box_trampoline::<DropBomb>(bomb_user) };

        // key_visitor_trampoline
        fn bomb_key(_: &[u8]) -> ControlFlow<()> {
            std::panic::panic_any(DropBomb(true));
        }
        let mut key_fn: fn(&[u8]) -> ControlFlow<()> = bomb_key;
        assert_eq!(
            unsafe {
                key_visitor_trampoline::<fn(&[u8]) -> ControlFlow<()>>(
                    (&raw mut key_fn).cast::<c_void>(),
                    PcBytes::from_borrowed(b"k"),
                )
            },
            PLUGIN_PANICKED
        );

        // feature_visitor_trampoline
        fn bomb_feature(_: FeatureInfo) -> ControlFlow<()> {
            std::panic::panic_any(DropBomb(true));
        }
        let mut feature_fn: fn(FeatureInfo) -> ControlFlow<()> = bomb_feature;
        let raw = FeatureInfoV1 {
            struct_size: size_of::<FeatureInfoV1>() as u32,
            version: FEATURE_INFO_VERSION,
            kind: FEATURE_KIND_INTERFACE,
            state: FEATURE_STATE_AVAILABLE,
            interface_version: 1,
            reserved: 0,
            name: PcStr::from_static("protoncord.features"),
            reason: PcStr::from_static(""),
        };
        assert_eq!(
            unsafe {
                feature_visitor_trampoline::<fn(FeatureInfo) -> ControlFlow<()>>(
                    (&raw mut feature_fn).cast::<c_void>(),
                    &raw,
                )
            },
            PLUGIN_PANICKED
        );

        // Lifecycle shims (init, start, stop, destroy)
        #[allow(dead_code)]
        struct BombPlugin(DropBomb);
        impl Plugin for BombPlugin {
            fn new(_host: Host) -> Result<Self, Status> {
                Ok(Self(DropBomb(true)))
            }
            fn start(&mut self) -> Result<(), Status> {
                std::panic::panic_any(DropBomb(true));
            }
            fn stop(&mut self) -> Result<(), Status> {
                std::panic::panic_any(DropBomb(true));
            }
        }
        struct InitBombPlugin;
        impl Plugin for InitBombPlugin {
            fn new(_host: Host) -> Result<Self, Status> {
                std::panic::panic_any(DropBomb(true));
            }
            fn start(&mut self) -> Result<(), Status> {
                Ok(())
            }
        }
        unsafe extern "C" fn stub_log(_: *mut c_void, _: LogLevel, _: PcStr) {}
        unsafe extern "C" fn stub_data_dir(
            _: *mut c_void,
            _: *mut u8,
            _: usize,
            _: *mut usize,
        ) -> Status {
            OK
        }
        unsafe extern "C" fn stub_get_interface(
            _: *mut c_void,
            _: PcStr,
            _: u32,
            _: *mut *const c_void,
        ) -> Status {
            NOT_FOUND
        }
        let host_api = HostApiV1 {
            struct_size: size_of::<HostApiV1>() as u32,
            abi_version: ABI_VERSION,
            context: ptr::null_mut(),
            log: stub_log,
            data_dir: stub_data_dir,
            get_interface: stub_get_interface,
        };
        let mut init_out = ptr::null_mut();
        assert_eq!(
            unsafe { plugin_init::<InitBombPlugin>(&host_api, &mut init_out) },
            PLUGIN_PANICKED
        );
        let mut instance = ptr::null_mut();
        assert_eq!(unsafe { plugin_init::<BombPlugin>(&host_api, &mut instance) }, OK);
        assert_eq!(unsafe { plugin_start::<BombPlugin>(instance) }, PLUGIN_PANICKED);
        assert_eq!(unsafe { plugin_stop::<BombPlugin>(instance) }, PLUGIN_PANICKED);
        unsafe { plugin_destroy::<BombPlugin>(instance) };
    }

    #[test]
    fn size_prefix_and_null_fn_pointer_validation_prevent_oob_reads() {
        #[repr(C, align(8))]
        struct PrefixOnly {
            struct_size: u32,
            version: u32,
        }

        // Truncated HostApiV1 (only 8 bytes allocated).
        let short_host = PrefixOnly {
            struct_size: size_of::<PrefixOnly>() as u32,
            version: ABI_VERSION,
        };
        assert_eq!(
            unsafe { Host::from_raw((&raw const short_host).cast::<HostApiV1>()) }.err(),
            Some(INCOMPATIBLE_ABI)
        );

        // Full-size HostApiV1 with a null function pointer slot.
        #[repr(C, align(8))]
        struct RawHostTable {
            struct_size: u32,
            abi_version: u32,
            context: *mut c_void,
            log: *const c_void,
            data_dir: *const c_void,
            get_interface: *const c_void,
        }
        let null_fn_host = RawHostTable {
            struct_size: size_of::<HostApiV1>() as u32,
            abi_version: ABI_VERSION,
            context: ptr::null_mut(),
            log: ptr::null(),
            data_dir: ptr::null(),
            get_interface: ptr::null(),
        };
        assert_eq!(
            unsafe { Host::from_raw((&raw const null_fn_host).cast::<HostApiV1>()) }.err(),
            Some(INCOMPATIBLE_ABI)
        );

        // Truncated interface tables returned from get_interface.
        unsafe extern "C" fn stub_log(_: *mut c_void, _: LogLevel, _: PcStr) {}
        unsafe extern "C" fn stub_data_dir(
            _: *mut c_void,
            _: *mut u8,
            _: usize,
            _: *mut usize,
        ) -> Status {
            OK
        }
        unsafe extern "C" fn return_context_ptr(
            ctx: *mut c_void,
            _: PcStr,
            _: u32,
            output: *mut *const c_void,
        ) -> Status {
            unsafe { *output = ctx.cast_const() };
            OK
        }

        let short_iface = PrefixOnly {
            struct_size: size_of::<PrefixOnly>() as u32,
            version: 1,
        };
        let host_api_short = HostApiV1 {
            struct_size: size_of::<HostApiV1>() as u32,
            abi_version: ABI_VERSION,
            context: (&raw const short_iface).cast_mut().cast(),
            log: stub_log,
            data_dir: stub_data_dir,
            get_interface: return_context_ptr,
        };
        let host = unsafe { Host::from_raw(&host_api_short) }.unwrap();
        assert_eq!(host.window().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.settings().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.features().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.tasks().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.storage().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.messaging().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.secrets().err(), Some(INCOMPATIBLE_ABI));

        // Full-size zeroed interface table (null function pointers) rejected as INCOMPATIBLE_ABI.
        #[repr(C, align(8))]
        struct ZeroedTable {
            struct_size: u32,
            version: u32,
            rest: [u8; 96],
        }
        let zeroed_iface = ZeroedTable {
            struct_size: 104,
            version: 1,
            rest: [0u8; 96],
        };
        let host_api_null_fns = HostApiV1 {
            struct_size: size_of::<HostApiV1>() as u32,
            abi_version: ABI_VERSION,
            context: (&raw const zeroed_iface).cast_mut().cast(),
            log: stub_log,
            data_dir: stub_data_dir,
            get_interface: return_context_ptr,
        };
        let host = unsafe { Host::from_raw(&host_api_null_fns) }.unwrap();
        assert_eq!(host.window().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.settings().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.features().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.tasks().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.storage().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.messaging().err(), Some(INCOMPATIBLE_ABI));
        assert_eq!(host.secrets().err(), Some(INCOMPATIBLE_ABI));

        // Truncated FeatureInfoV1 passed to feature_visitor_trampoline.
        fn never_called(_: FeatureInfo) -> ControlFlow<()> {
            panic!("visitor must not run for truncated FeatureInfoV1");
        }
        let mut visitor: fn(FeatureInfo) -> ControlFlow<()> = never_called;
        let short_feature = PrefixOnly {
            struct_size: size_of::<PrefixOnly>() as u32,
            version: FEATURE_INFO_VERSION,
        };
        assert_eq!(
            unsafe {
                feature_visitor_trampoline::<fn(FeatureInfo) -> ControlFlow<()>>(
                    (&raw mut visitor).cast::<c_void>(),
                    (&raw const short_feature).cast::<FeatureInfoV1>(),
                )
            },
            INCOMPATIBLE_ABI
        );
    }
}
