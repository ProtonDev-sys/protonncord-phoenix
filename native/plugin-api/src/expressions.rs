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
pub type ExpressionsFavoritesFn = unsafe extern "C" fn(*mut c_void, u32, *const TextSinkV1) -> Status;
pub type ExpressionsServerFn = unsafe extern "C" fn(*mut c_void, u64, *const TextSinkV1) -> Status;

/// `favorites` lists the account's favourite GIFs: `[{"url", "src",
/// "format", "width", "height"}]`, the latest first.
pub const FAVORITE_GIFS: u32 = 1;
/// `favorites` lists the account's favourite emojis: a standard emoji's
/// name (`"skull"`) or a server emoji's ID, in the account's order.
pub const FAVORITE_EMOJIS: u32 = 2;
/// `favorites` lists the account's favourite stickers' IDs, as strings.
pub const FAVORITE_STICKERS: u32 = 3;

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
    /// Since ABI 1.9, appended: check `struct_size` first. Writes the
    /// account's favourites of one kind (`FAVORITE_GIFS`, `FAVORITE_EMOJIS`
    /// or `FAVORITE_STICKERS`) as JSON. `INVALID_STATE` before Phoenix has
    /// signed in, `DENIED` without `account: expressions`.
    pub favorites: ExpressionsFavoritesFn,
    /// Since ABI 1.9, appended. Writes a server's own emojis and stickers
    /// as JSON: `{"emojis": [{"id", "name", "animated"}], "stickers":
    /// [{"id", "name", "format_type"}]}`. `NOT_FOUND` for a server the
    /// account is not in, `DENIED` without `account: expressions`.
    pub server: ExpressionsServerFn,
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

    /// The account's favourites of one kind as JSON: `FAVORITE_GIFS`,
    /// `FAVORITE_EMOJIS` or `FAVORITE_STICKERS`.
    pub fn favorites(self, kind: u32) -> Result<String, Status> {
        self.reaches(std::mem::offset_of!(ExpressionsApiV1, favorites))?;
        let mut text = String::new();
        let sink = crate::system::text_sink(&mut text);
        let table = unsafe { &*self.table };
        // SAFETY: the table has `favorites`; the sink lives for this call.
        status_result(unsafe { (table.favorites)(table.context, kind, &raw const sink) })?;
        Ok(text)
    }

    /// A server's own emojis and stickers as JSON.
    pub fn server(self, guild: u64) -> Result<String, Status> {
        self.reaches(std::mem::offset_of!(ExpressionsApiV1, server))?;
        let mut text = String::new();
        let sink = crate::system::text_sink(&mut text);
        let table = unsafe { &*self.table };
        // SAFETY: the table has `server`; the sink lives for this call.
        status_result(unsafe { (table.server)(table.context, guild, &raw const sink) })?;
        Ok(text)
    }

    /// `UNSUPPORTED` when the host's table ends before the field at `offset`.
    fn reaches(self, offset: usize) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        if (table.struct_size as usize) < offset + size_of::<usize>() {
            return Err(UNSUPPORTED);
        }
        Ok(())
    }

    fn react_with(self, channel: u64, message: u64, emoji: &str, flags: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // A host that ends the table before `react` cannot react.
        self.reaches(std::mem::offset_of!(ExpressionsApiV1, react))?;
        // SAFETY: the text lives for this call, and the size covers `react`.
        status_result(unsafe { (table.react)(table.context, channel, message, PcStr::from_borrowed(emoji), flags) })
    }
}
