//! Text fields on ProtonnCord's pages. Phoenix has no text field the page
//! builders can make, so `gpui.rs` draws one as a full-width button with
//! the text over it: clicking it focuses the field. This module keeps each
//! field's text and, while one is focused, takes the keys typed into
//! Phoenix's window before Phoenix sees them.
//!
//! Phoenix's message loop translates keys into characters before it
//! dispatches them, so a `WM_CHAR` follows a key whether or not its
//! `WM_KEYDOWN` reaches Phoenix. A field loses focus to any mouse button
//! pressed in the window, to the window losing focus, and to Escape, Enter
//! and Tab. Its own click, on the button's release, focuses it again.

use std::{
    collections::HashMap,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::GetKeyState,
        WindowsAndMessaging::{CallWindowProcW, GWLP_WNDPROC, SetWindowLongPtrW, WNDPROC},
    },
};

/// The longest text a field keeps, in characters.
const MAX_LENGTH: usize = 4000;

const WM_KILLFOCUS: u32 = 0x0008;
const WM_KEYDOWN: u32 = 0x0100;
const WM_CHAR: u32 = 0x0102;
const WM_NCLBUTTONDOWN: u32 = 0x00a1;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_XBUTTONDOWN: u32 = 0x020b;

const VK_BACK: usize = 0x08;
const VK_TAB: usize = 0x09;
const VK_RETURN: usize = 0x0d;
const VK_SHIFT: usize = 0x10;
const VK_CONTROL: usize = 0x11;
const VK_MENU: usize = 0x12;
const VK_CAPITAL: usize = 0x14;
const VK_ESCAPE: usize = 0x1b;
const VK_LWIN: usize = 0x5b;
const VK_RWIN: usize = 0x5c;
const VK_V: usize = 0x56;

/// What is done with a field's text when it loses focus having changed:
/// given the field's key and its text.
pub(crate) type Commit = fn(&str, &str);

#[derive(Default)]
struct State {
    /// The focused field's key, what to do with its text, and its text
    /// when it was focused.
    focused: Option<(String, Option<Commit>, String)>,
    texts: HashMap<String, String>,
    /// The first half of a character outside the Basic Multilingual Plane,
    /// waiting for its second.
    high: Option<u16>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Phoenix's window procedure, once a field has wired this one in front.
static WINDOW_PROC: AtomicUsize = AtomicUsize::new(0);

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(State::default))
}

/// The field's text.
pub(crate) fn text(key: &str) -> String {
    with(|state| state.texts.get(key).cloned().unwrap_or_default())
}

/// Clears `key`'s text (whether or not it is focused).
pub(crate) fn clear(key: &str) {
    with(|state| {
        state.texts.remove(key);
    });
}

/// Sets the field's text, as a plugin's page publishes it. A focused field
/// keeps what is being typed.
pub(crate) fn set_text(key: &str, text: &str) {
    with(|state| {
        if state.focused.as_ref().is_none_or(|(focused, ..)| focused != key) {
            state.texts.insert(key.to_owned(), text.to_owned());
        }
    });
}

/// Whether the field takes the keys typed now.
pub(crate) fn is_focused(key: &str) -> bool {
    with(|state| state.focused.as_ref().is_some_and(|(focused, ..)| focused == key))
}

/// Focuses the field, leaving any other; `commit` gets its text when it
/// loses focus having changed. Runs on Phoenix's UI thread, from the
/// field's click.
pub(crate) fn focus(key: &str, commit: Option<Commit>) {
    if !wire() {
        crate::log("settings", "WARN", "a text field cannot take the keyboard");
        return;
    }
    blur();
    with(|state| {
        let text = state.texts.get(key).cloned().unwrap_or_default();
        state.focused = Some((key.to_owned(), commit, text));
        state.high = None;
    });
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// Leaves the focused field, if one is, committing its text if it changed.
pub(crate) fn blur() {
    let left = with(|state| {
        let (key, commit, before) = state.focused.take()?;
        let text = state.texts.get(&key).cloned().unwrap_or_default();
        Some((key, commit, before, text))
    });
    let Some((key, commit, before, text)) = left else { return };
    if let Some(commit) = commit
        && text != before
    {
        commit(&key, &text);
    }
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// Puts this module's procedure in front of Phoenix's window, once.
fn wire() -> bool {
    if WINDOW_PROC.load(Ordering::Acquire) != 0 {
        return true;
    }
    let window = crate::window::handle();
    if window.is_null() {
        return false;
    }
    // SAFETY: subclasses Phoenix's window on its own thread; `window_proc`
    // passes every message it does not take to the procedure it replaced.
    let previous = unsafe { SetWindowLongPtrW(window, GWLP_WNDPROC, window_proc as *const () as isize) };
    if previous == 0 {
        return false;
    }
    WINDOW_PROC.store(previous as usize, Ordering::Release);
    true
}

/// What a key or character does to a field.
#[derive(Debug, PartialEq, Eq)]
enum Edit {
    Insert(char),
    Backspace,
    /// Ctrl+Backspace: the word before the end, and the spaces after it.
    BackspaceWord,
    /// Escape: empties a field with text in it, and leaves an empty one.
    Escape,
    /// Enter or Tab.
    Leave,
    Paste,
    /// Taken from Phoenix, and nothing done with it.
    Nothing,
}

/// What `WM_KEYDOWN` of `key` does, or `None` to pass it to Phoenix.
fn key_edit(key: usize, control: bool) -> Option<Edit> {
    Some(match key {
        // Phoenix keeps track of the modifiers itself.
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_CAPITAL | VK_LWIN | VK_RWIN => return None,
        VK_BACK if control => Edit::BackspaceWord,
        VK_BACK => Edit::Backspace,
        VK_ESCAPE => Edit::Escape,
        VK_RETURN | VK_TAB => Edit::Leave,
        VK_V if control => Edit::Paste,
        _ => Edit::Nothing,
    })
}

/// Applies `edit` to `text`. Whether the text changed.
fn apply(text: &mut String, edit: &Edit, pasted: impl FnOnce() -> Option<String>) -> bool {
    let before = text.len();
    match edit {
        Edit::Insert(character) => {
            if text.chars().count() < MAX_LENGTH {
                text.push(*character);
            }
        }
        Edit::Backspace => {
            text.pop();
        }
        Edit::BackspaceWord => {
            let trimmed = text.trim_end().len();
            let start = text[..trimmed].rfind(char::is_whitespace).map_or(0, |at| at + 1);
            text.truncate(start);
        }
        Edit::Escape => text.clear(),
        Edit::Paste => {
            // One line: a field holds no line breaks.
            let pasted = pasted().unwrap_or_default();
            let line = pasted.split(['\r', '\n']).map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ");
            let room = MAX_LENGTH.saturating_sub(text.chars().count());
            text.extend(line.chars().filter(|character| !character.is_control()).take(room));
        }
        Edit::Leave | Edit::Nothing => {}
    }
    text.len() != before
}

/// Applies `edit` to the focused field. Escape in an empty field, Enter
/// and Tab leave it.
fn edit_focused(edit: Edit) {
    let leave = with(|state| {
        let Some((key, ..)) = &state.focused else { return false };
        let text = state.texts.entry(key.clone()).or_default();
        let leave = matches!(edit, Edit::Leave) || (edit == Edit::Escape && text.is_empty());
        let changed = apply(text, &edit, || crate::desktop::clipboard_text().map(|text| text.to_string()));
        if changed {
            crate::palette::refresh_windows_ui();
            crate::window::refresh();
        }
        leave
    });
    if leave {
        blur();
    }
}

/// A UTF-16 unit typed into the focused field: a character, or half of one.
fn type_unit(unit: u16) {
    let character = with(|state| match (state.high.take(), unit) {
        (_, 0xd800..=0xdbff) => {
            state.high = Some(unit);
            None
        }
        (Some(high), 0xdc00..=0xdfff) => char::decode_utf16([high, unit]).next().and_then(Result::ok),
        (_, 0xdc00..=0xdfff) => None,
        _ => char::from_u32(u32::from(unit)),
    });
    // Control characters come from keys handled as keys.
    if let Some(character) = character.filter(|character| !character.is_control()) {
        edit_focused(Edit::Insert(character));
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let focused = with(|state| state.focused.is_some());
    if focused {
        let taken = std::panic::catch_unwind(|| match message {
            WM_KEYDOWN => {
                // SAFETY: reads the calling thread's keyboard state.
                let control = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
                key_edit(wparam, control).map(edit_focused).is_some()
            }
            WM_CHAR => {
                type_unit(wparam as u16);
                true
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_NCLBUTTONDOWN | WM_KILLFOCUS => {
                blur();
                false
            }
            _ => false,
        });
        if matches!(taken, Ok(true)) {
            return 0;
        }
    }
    let previous = WINDOW_PROC.load(Ordering::Acquire);
    // SAFETY: the procedure this one replaced, with the message as received.
    unsafe { CallWindowProcW(std::mem::transmute::<usize, WNDPROC>(previous), window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edited(text: &str, edit: Edit) -> String {
        let mut text = text.to_owned();
        apply(&mut text, &edit, || Some("  first line\r\nsecond\tline \n".to_owned()));
        text
    }

    #[test]
    fn keys_edit_the_end_of_the_text() {
        assert_eq!(edited("tran", Edit::Insert('s')), "trans");
        assert_eq!(edited("trans", Edit::Backspace), "tran");
        assert_eq!(edited("", Edit::Backspace), "");
        assert_eq!(edited("hide the messages  ", Edit::BackspaceWord), "hide the ");
        assert_eq!(edited("word", Edit::BackspaceWord), "");
        assert_eq!(edited("text", Edit::Escape), "");
        // Pasted lines are joined into one, without control characters.
        assert_eq!(edited("a ", Edit::Paste), "a first line secondline");
        assert_eq!(edited("same", Edit::Leave), "same");
    }

    #[test]
    fn a_field_holds_at_most_its_length() {
        let mut text = "x".repeat(MAX_LENGTH);
        assert!(!apply(&mut text, &Edit::Insert('y'), || None));
        assert!(!apply(&mut text, &Edit::Paste, || Some("more".into())));
        assert_eq!(text.chars().count(), MAX_LENGTH);
    }

    #[test]
    fn modifiers_reach_phoenix_and_other_keys_do_not() {
        assert_eq!(key_edit(VK_CONTROL, false), None);
        assert_eq!(key_edit(VK_SHIFT, true), None);
        assert_eq!(key_edit(VK_V, true), Some(Edit::Paste));
        assert_eq!(key_edit(VK_V, false), Some(Edit::Nothing));
        assert_eq!(key_edit(VK_BACK, true), Some(Edit::BackspaceWord));
        assert_eq!(key_edit(VK_ESCAPE, false), Some(Edit::Escape));
        assert_eq!(key_edit(0x4b, true), Some(Edit::Nothing));
    }
}
