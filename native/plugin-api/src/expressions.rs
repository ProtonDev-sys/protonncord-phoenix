//! `protoncord.expressions`: how Phoenix offers emojis, stickers and GIFs.
//! A plugin gives the host rules; the host applies them in Phoenix's own
//! code, so nothing waits on the plugin while the user types or picks.

use super::*;

pub const EXPRESSIONS_INTERFACE_NAME: &str = "protoncord.expressions";
pub const EXPRESSIONS_INTERFACE_VERSION: u32 = 1;
/// The longest rules a plugin may give, in bytes.
pub const MAX_EXPRESSION_RULES: usize = 64 * 1024;

pub type ExpressionsSetRulesFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;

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
}

impl Host {
    pub fn expressions(self) -> Result<Expressions, Status> {
        let table = self.lookup::<ExpressionsApiV1>(EXPRESSIONS_INTERFACE_NAME, EXPRESSIONS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ExpressionsApiV1>()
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
}
