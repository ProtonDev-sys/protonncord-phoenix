//! `protoncord.composer`: the text field that has the keyboard in Phoenix's
//! window, such as the message box or a message's editor, as a plugin
//! helps the user type in it: what it holds and where the caret is, keys
//! the plugin takes while it has the keyboard, and edits made as typing.

use super::*;

pub const COMPOSER_INTERFACE_NAME: &str = "protoncord.composer";
pub const COMPOSER_INTERFACE_VERSION: u32 = 1;
/// The events a handler is told: the field's text or caret changed, or a
/// field got or lost the keyboard,
pub const COMPOSER_CHANGED: u32 = 1;
/// or one of the plugin's keys was pressed in it, which Phoenix was not
/// given.
pub const COMPOSER_KEY: u32 = 2;
/// The most keys a plugin may take.
pub const MAX_COMPOSER_KEYS: usize = 16;
/// The largest list of keys, in bytes of JSON.
pub const MAX_COMPOSER_KEYS_JSON: usize = 4 * 1024;
/// The largest edit, in bytes of JSON.
pub const MAX_COMPOSER_EDIT: usize = 16 * 1024;
/// The most text a field's state carries, in UTF-16 code units: a field
/// holding more is reported without its text.
pub const MAX_COMPOSER_TEXT: usize = 16 * 1024;

/// `(user, COMPOSER_CHANGED or COMPOSER_KEY, key, json)`: the key pressed
/// (`""` for a change) and the field's state, as [`Composer::read`] gives it.
pub type ComposerEventFn = unsafe extern "C" fn(*mut c_void, u32, PcStr, PcStr);
pub type ComposerSetHandlerFn = unsafe extern "C" fn(*mut c_void, Option<ComposerEventFn>, *mut c_void) -> Status;
/// `(context, json)`: replaces the plugin's keys, or makes an edit.
pub type ComposerTextFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
pub type ComposerReadFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;

#[repr(C)]
pub struct ComposerApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, the handler told of changes and of
    /// the plugin's keys. Needs `messages: rewrite`.
    pub set_handler: ComposerSetHandlerFn,
    /// Replaces the keys the plugin takes while one of Phoenix's text
    /// fields has the keyboard, a JSON array of at most
    /// [`MAX_COMPOSER_KEYS`] such as `["Tab", "Shift+Tab", "Ctrl+Space"]`.
    /// `[]` gives them back. Needs `discord: interface`.
    pub set_keys: ComposerTextFn,
    /// Changes the field's text as typing would, and waits until it has.
    /// Needs `messages: rewrite`, and works only within a few seconds of
    /// one of the plugin's keys or a click on something of the plugin's.
    pub edit: ComposerTextFn,
    /// Writes the field's state now. Needs `messages: rewrite`.
    pub read: ComposerReadFn,
}

/// What the handler is told.
#[derive(Clone, Copy, Debug)]
pub struct ComposerEvent<'a> {
    /// [`COMPOSER_CHANGED`] or [`COMPOSER_KEY`].
    pub kind: u32,
    /// The key, as the plugin named it, for [`COMPOSER_KEY`].
    pub key: &'a str,
    /// The field's state: `{"version", "focused", "channel", "text",
    /// "start", "end", "box"}`. Offsets count UTF-16 code units, as
    /// Windows does; `start` and `end` are the selection, equal when it is
    /// the caret alone. `box` is where the field is, in Phoenix's window's
    /// logical pixels. A field that does not have the keyboard is
    /// `{"version", "focused": false}`.
    pub json: &'a str,
}

/// An edit of the field's text, made as typing makes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComposerEdit<'a> {
    /// The state's `version` the offsets are of. The host refuses the edit
    /// with `CONFLICT` once the text has changed since.
    pub version: u64,
    /// The text from `start` to `end` is replaced with `text`, and the
    /// caret put at `caret`, in the text after the edit.
    pub start: usize,
    pub end: usize,
    pub text: &'a str,
    pub caret: usize,
    /// How many code units after the caret are left selected, so what is
    /// typed next replaces them, as an argument filled in for the user is.
    pub select: usize,
}

impl ComposerEdit<'_> {
    pub fn json(&self) -> String {
        let select = if self.select > 0 { format!(r#","select":{}"#, self.select) } else { String::new() };
        format!(
            r#"{{"version":{},"start":{},"end":{},"text":{},"caret":{}{select}}}"#,
            self.version,
            self.start,
            self.end,
            crate::chat::json_string(self.text),
            self.caret
        )
    }
}

/// The edit that gives `key` to Phoenix after all, as if the plugin had not
/// taken it.
pub fn press_json(version: u64, key: &str) -> String {
    format!(r#"{{"version":{version},"press":{}}}"#, crate::chat::json_string(key))
}

type BoxedComposerHandler = Box<dyn Fn(&ComposerEvent<'_>) + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Composer {
    table: *const ComposerApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Composer {}
unsafe impl Sync for Composer {}

impl Host {
    pub fn composer(self) -> Result<Composer, Status> {
        let table = self.lookup::<ComposerApiV1>(COMPOSER_INTERFACE_NAME, COMPOSER_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ComposerApiV1>()
                && (*table).version >= COMPOSER_INTERFACE_VERSION
                && (&raw const (*table).set_handler).cast::<Option<ComposerSetHandlerFn>>().read().is_some()
                && (&raw const (*table).set_keys).cast::<Option<ComposerTextFn>>().read().is_some()
                && (&raw const (*table).edit).cast::<Option<ComposerTextFn>>().read().is_some()
                && (&raw const (*table).read).cast::<Option<ComposerReadFn>>().read().is_some()
        };
        valid.then_some(Composer { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Composer {
    /// Takes `keys` while a text field of Phoenix's has the keyboard:
    /// `Tab`, `Enter`, `Escape`, `Space`, `Backspace`, the arrows, `Home`,
    /// `End`, `PageUp`, `PageDown`, `Delete`, letters, digits and `F1` to
    /// `F24`, each with any of `Ctrl+`, `Alt+` and `Shift+`.
    pub fn set_keys(self, keys: &[&str]) -> Result<(), Status> {
        let items: Vec<String> = keys.iter().map(|key| crate::chat::json_string(key)).collect();
        let json = format!("[{}]", items.join(","));
        let table = unsafe { &*self.table };
        // SAFETY: the text is lent for this call.
        status_result(unsafe { (table.set_keys)(table.context, PcStr::from_borrowed(&json)) })
    }

    /// Makes an edit, and waits until the field shows it (a moment).
    /// `CONFLICT` when the text changed since the version the edit is of,
    /// `DENIED` outside the few seconds after the user's key or click,
    /// `NOT_FOUND` when no text field has the keyboard, `ERROR` when the
    /// field did not end as the edit says (the user typed meanwhile).
    pub fn edit(self, edit: &ComposerEdit<'_>) -> Result<(), Status> {
        self.edit_json(&edit.json())
    }

    /// Gives `key` to Phoenix after all, as when the plugin had not taken it.
    pub fn press(self, version: u64, key: &str) -> Result<(), Status> {
        self.edit_json(&press_json(version, key))
    }

    fn edit_json(self, json: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: the text is lent for this call.
        status_result(unsafe { (table.edit)(table.context, PcStr::from_borrowed(json)) })
    }

    /// The field's state now, as the handler is given it.
    pub fn read(self) -> Result<String, Status> {
        let mut output = String::new();
        let sink = crate::system::text_sink(&mut output);
        let table = unsafe { &*self.table };
        // SAFETY: the sink writes to `output` for the length of the call.
        status_result(unsafe { (table.read)(table.context, &raw const sink) }).map(|()| output)
    }

    /// Sets the handler told of changes and of the plugin's keys, on a
    /// thread of the host's, in order.
    pub fn set_handler(self, handler: impl Fn(&ComposerEvent<'_>) + Send + Sync + 'static) -> Result<(), Status> {
        // The handler lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedComposerHandler = Box::into_raw(Box::new(Box::new(handler)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the handler's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_handler)(table.context, Some(composer_trampoline), user.cast()) })
    }

    pub fn clear_handler(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_handler)(table.context, None, ptr::null_mut()) })
    }
}

unsafe extern "C" fn composer_trampoline(user: *mut c_void, kind: u32, key: PcStr, json: PcStr) {
    let _ = catch_boundary(|| {
        if kind != COMPOSER_CHANGED && kind != COMPOSER_KEY {
            return;
        }
        // SAFETY: `user` is the handler `Composer::set_handler` registered;
        // the text is lent for this call.
        let handler = unsafe { &*user.cast::<BoxedComposerHandler>() };
        let (Ok(key), Ok(json)) = (unsafe { key.as_str() }, unsafe { json.as_str() }) else { return };
        handler(&ComposerEvent { kind, key, json });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_laid_out_as_the_header_says() {
        assert_eq!(size_of::<ComposerApiV1>(), 48);
        assert_eq!(std::mem::offset_of!(ComposerApiV1, read), 40);
    }

    #[test]
    fn edits_are_json() {
        let edit = ComposerEdit { version: 7, start: 1, end: 3, text: "a\n\"b\"", caret: 6, select: 0 };
        assert_eq!(edit.json(), r#"{"version":7,"start":1,"end":3,"text":"a\n\"b\"","caret":6}"#);
        let edit = ComposerEdit { version: 7, start: 0, end: 0, text: "f(a)", caret: 2, select: 1 };
        assert_eq!(edit.json(), r#"{"version":7,"start":0,"end":0,"text":"f(a)","caret":2,"select":1}"#);
        assert_eq!(press_json(2, "Tab"), r#"{"version":2,"press":"Tab"}"#);
    }
}
