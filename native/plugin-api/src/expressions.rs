//! `protoncord.expressions`: how Phoenix offers emojis, stickers and GIFs.
//! A plugin gives the host rules; the host applies them in Phoenix's own
//! code, so nothing waits on the plugin while the user types or picks.

use super::*;

pub const EXPRESSIONS_INTERFACE_NAME: &str = "protoncord.expressions";
pub const EXPRESSIONS_INTERFACE_VERSION: u32 = 1;
/// The longest rules a plugin may give, in bytes.
pub const MAX_EXPRESSION_RULES: usize = 64 * 1024;

pub type ExpressionsSetRulesFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
pub type ExpressionsReactFn = unsafe extern "C" fn(*mut c_void, u64, u64, PcStr, u32) -> Status;

/// `react` takes the account's reaction off instead of adding it.
pub const REACT_REMOVE: u32 = 1;

#[repr(C)]
pub struct ExpressionsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Replaces this plugin's rules with a JSON object, or removes them when
    /// empty. `INVALID_ARGUMENT` for rules the host cannot read,
    /// `UNSUPPORTED` when this Phoenix build has no place for one of them,
    /// `DENIED` without `discord: interface`.
    pub set_rules: ExpressionsSetRulesFn,
    /// Since ABI 1.9, appended: check `struct_size` first. Reacts to a
    /// message as the account, through Phoenix's own action: `emoji` is a
    /// standard emoji (`💀`) or a server's (`name:id`, `<:name:id>`,
    /// `<a:name:id>`); `REACT_REMOVE` in `flags` takes the reaction off.
    /// `OK` once it is queued on Phoenix's UI thread; `INVALID_ARGUMENT`
    /// for an emoji or IDs it cannot use, `INVALID_STATE` while Phoenix
    /// cannot take it, `UNSUPPORTED` when this build has no place to react,
    /// `DENIED` without `messages: send`.
    pub react: ExpressionsReactFn,
}

impl Host {
    pub fn expressions(self) -> Result<Expressions, Status> {
        let table = self.lookup::<ExpressionsApiV1>(EXPRESSIONS_INTERFACE_NAME, EXPRESSIONS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= std::mem::offset_of!(ExpressionsApiV1, react)
                && (*table).version >= EXPRESSIONS_INTERFACE_VERSION
                && (&raw const (*table).set_rules).cast::<Option<ExpressionsSetRulesFn>>().read().is_some()
        };
        valid.then_some(Expressions { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Expressions {
    table: *const ExpressionsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Expressions {}
unsafe impl Sync for Expressions {}

impl Expressions {
    /// Replaces this plugin's rules, such as
    /// `{"emoji_autocomplete": {"servers": "none"}}`.
    pub fn set_rules(self, json: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: the text lives for this call.
        status_result(unsafe { (table.set_rules)(table.context, PcStr::from_borrowed(json)) })
    }

    /// Removes this plugin's rules.
    pub fn clear(self) -> Result<(), Status> {
        self.set_rules("")
    }

    /// Adds the account's reaction `emoji` to a message: a standard emoji
    /// such as `💀`, or a server's as `name:id`.
    pub fn react(self, channel: u64, message: u64, emoji: &str) -> Result<(), Status> {
        self.react_with(channel, message, emoji, 0)
    }

    /// Takes the account's reaction `emoji` off a message.
    pub fn unreact(self, channel: u64, message: u64, emoji: &str) -> Result<(), Status> {
        self.react_with(channel, message, emoji, REACT_REMOVE)
    }

    fn react_with(self, channel: u64, message: u64, emoji: &str, flags: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // A host that ends the table before `react` cannot react.
        if (table.struct_size as usize) < size_of::<ExpressionsApiV1>() {
            return Err(UNSUPPORTED);
        }
        // SAFETY: the text lives for this call, and the size covers `react`.
        status_result(unsafe { (table.react)(table.context, channel, message, PcStr::from_borrowed(emoji), flags) })
    }
}
