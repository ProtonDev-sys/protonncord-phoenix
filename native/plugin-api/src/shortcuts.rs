//! `protoncord.shortcuts`: keyboard shortcuts a plugin is told of when the
//! user presses them in Phoenix's windows. The plugin names its chords; the
//! host watches the keys and tells it of its own chords alone, never of any
//! other key.

use super::*;

pub const SHORTCUTS_INTERFACE_NAME: &str = "protoncord.shortcuts";
pub const SHORTCUTS_INTERFACE_VERSION: u32 = 1;
/// The most shortcuts a plugin may have.
pub const MAX_SHORTCUTS: usize = 16;
/// The largest list of shortcuts, in bytes of JSON.
pub const MAX_SHORTCUTS_JSON: usize = 16 * 1024;
/// The events a handler is told: one of the plugin's chords was pressed,
pub const SHORTCUT_PRESSED: u32 = 1;
/// and, after that, its Ctrl or Alt was let go, as when the user lets go
/// of Ctrl after Ctrl+Tab; letting go of Shift is not a release. A chord
/// of F1 to F24 alone is never released. The JSON is the same as the press's.
pub const SHORTCUT_RELEASED: u32 = 2;

/// `(user, SHORTCUT_PRESSED or SHORTCUT_RELEASED, id, json)`: the chord's ID, and
/// `{"keys", "channel"}`, the chord as the host writes it and the channel
/// open in Phoenix's main view as a string (`"0"` when none is, or when the
/// plugin may not see conversations: `account: conversations`).
pub type ShortcutFn = unsafe extern "C" fn(*mut c_void, u32, PcStr, PcStr);
/// `(context, json)`: replaces the plugin's shortcuts.
pub type ShortcutsSetFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
pub type ShortcutsSetHandlerFn = unsafe extern "C" fn(*mut c_void, Option<ShortcutFn>, *mut c_void) -> Status;

#[repr(C)]
pub struct ShortcutsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Replaces the plugin's shortcuts with the JSON array `json`, each
    /// `{"id", "keys", "title"}`: an ID of 1 to 64 printable ASCII
    /// characters, a chord such as `"Ctrl+Shift+K"`, and what it does in a
    /// few words, shown on the plugin's page. `[]` removes them, as
    /// unloading does. `INVALID_ARGUMENT` for a chord the host cannot
    /// watch; `CONFLICT` for one another plugin has or the host keeps.
    pub set: ShortcutsSetFn,
    /// Sets, or with `None` removes, the handler told of presses.
    pub set_handler: ShortcutsSetHandlerFn,
}

/// One of a plugin's shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut<'a> {
    pub id: &'a str,
    /// Modifiers and a key joined by `+`: `Ctrl`, `Alt` and `Shift`, then
    /// a letter, a digit, `F1` to `F24`, or a key such as `Tab`, `Space`,
    /// `Enter`, `Up`, `PageDown`, `,` or `/`.
    pub keys: &'a str,
    pub title: &'a str,
}

/// A press of one of the plugin's shortcuts, or the release of its
/// modifiers.
#[derive(Clone, Copy, Debug)]
pub struct Pressed<'a> {
    /// `SHORTCUT_PRESSED` or `SHORTCUT_RELEASED`.
    pub kind: u32,
    pub id: &'a str,
    pub json: &'a str,
}

impl Pressed<'_> {
    pub fn released(&self) -> bool {
        self.kind == SHORTCUT_RELEASED
    }

    /// The channel open in Phoenix's main view, or 0 (also for a plugin
    /// without `account: conversations`).
    pub fn channel(&self) -> u64 {
        let key = "\"channel\":\"";
        self.json
            .find(key)
            .and_then(|at| self.json[at + key.len()..].split('"').next())
            .and_then(|id| id.parse().ok())
            .unwrap_or(0)
    }
}

type BoxedShortcutHandler = Box<dyn Fn(&Pressed<'_>) + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Shortcuts {
    table: *const ShortcutsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Shortcuts {}
unsafe impl Sync for Shortcuts {}

impl Host {
    pub fn shortcuts(self) -> Result<Shortcuts, Status> {
        let table = self.lookup::<ShortcutsApiV1>(SHORTCUTS_INTERFACE_NAME, SHORTCUTS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ShortcutsApiV1>()
                && (*table).version >= SHORTCUTS_INTERFACE_VERSION
                && (&raw const (*table).set).cast::<Option<ShortcutsSetFn>>().read().is_some()
                && (&raw const (*table).set_handler).cast::<Option<ShortcutsSetHandlerFn>>().read().is_some()
        };
        valid.then_some(Shortcuts { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

/// The JSON `ShortcutsApiV1::set` takes.
pub fn shortcuts_json(shortcuts: &[Shortcut<'_>]) -> String {
    let items: Vec<String> = shortcuts
        .iter()
        .map(|shortcut| {
            format!(
                r#"{{"id":{},"keys":{},"title":{}}}"#,
                crate::chat::json_string(shortcut.id),
                crate::chat::json_string(shortcut.keys),
                crate::chat::json_string(shortcut.title)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

impl Shortcuts {
    /// Replaces the plugin's shortcuts.
    pub fn set(self, shortcuts: &[Shortcut<'_>]) -> Result<(), Status> {
        let json = shortcuts_json(shortcuts);
        let table = unsafe { &*self.table };
        // SAFETY: the text is lent for this call.
        status_result(unsafe { (table.set)(table.context, PcStr::from_borrowed(&json)) })
    }

    /// Removes the plugin's shortcuts.
    pub fn clear(self) -> Result<(), Status> {
        self.set(&[])
    }

    /// Sets the handler told when one of the plugin's chords is pressed.
    pub fn set_handler(self, handler: impl Fn(&Pressed<'_>) + Send + Sync + 'static) -> Result<(), Status> {
        // The handler lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedShortcutHandler = Box::into_raw(Box::new(Box::new(handler)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the handler's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_handler)(table.context, Some(shortcut_trampoline), user.cast()) })
    }

    pub fn clear_handler(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_handler)(table.context, None, ptr::null_mut()) })
    }
}

unsafe extern "C" fn shortcut_trampoline(user: *mut c_void, kind: u32, id: PcStr, json: PcStr) {
    let _ = catch_boundary(|| {
        if kind != SHORTCUT_PRESSED && kind != SHORTCUT_RELEASED {
            return;
        }
        // SAFETY: `user` is the handler `Shortcuts::set_handler` registered;
        // the text is lent for this call.
        let handler = unsafe { &*user.cast::<BoxedShortcutHandler>() };
        let (Ok(id), Ok(json)) = (unsafe { id.as_str() }, unsafe { json.as_str() }) else { return };
        handler(&Pressed { kind, id, json });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_laid_out_as_the_header_says() {
        assert_eq!(size_of::<ShortcutsApiV1>(), 32);
        assert_eq!(std::mem::offset_of!(ShortcutsApiV1, set_handler), 24);
    }

    #[test]
    fn shortcuts_are_json_and_presses_name_the_channel() {
        let json = shortcuts_json(&[Shortcut { id: "open", keys: "Ctrl+Shift+P", title: "Open \"it\"" }]);
        assert_eq!(json, r#"[{"id":"open","keys":"Ctrl+Shift+P","title":"Open \"it\""}]"#);
        let pressed = Pressed { kind: SHORTCUT_PRESSED, id: "open", json: r#"{"keys":"Ctrl+Shift+P","channel":"1234"}"# };
        assert_eq!(pressed.channel(), 1234);
        assert!(!pressed.released());
        let released = Pressed { kind: SHORTCUT_RELEASED, id: "open", json: r#"{"keys":"F5","channel":"0"}"# };
        assert_eq!(released.channel(), 0);
        assert!(released.released());
    }
}
