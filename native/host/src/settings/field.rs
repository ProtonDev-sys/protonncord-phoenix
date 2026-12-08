//! Text fields on ProtonnCord's pages. Phoenix has no text field the page
//! builders can make, so `gpui.rs` draws one as a full-width button with
//! the text over it: clicking it focuses the field. This module keeps each
//! field's text and, while one is focused, edits it with the keys typed
//! into Phoenix's window before Phoenix sees them: a caret that moves, a
//! selection, the clipboard, undo.
//!
//! Phoenix asks its own key bindings about a key press before its window
//! is given it, so the keys a field acts on are taken as the UI thread
//! takes them from its queue (`key_hook`). A key that types is left: the
//! message loop makes its character, a `WM_CHAR`, which the window
//! procedure here takes, with the `WM_KEYDOWN` Phoenix is not to act on.
//! A field loses focus to any mouse button
//! pressed in the window, to the window losing focus, and to Escape, Enter
//! and Tab. Its own click, on the button's release, focuses it again.
//!
//! A dropdown's list borrows the keyboard the same way: its search field
//! is focused with a [`List`], which gets the keys that move through a
//! list instead of through the text.

use std::{
    collections::HashMap,
    ops::Range,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicI32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            CallNextHookEx, CallWindowProcW, GWLP_WNDPROC, GetClientRect, MSG, PM_REMOVE, SetWindowLongPtrW, SetWindowsHookExW,
            WH_GETMESSAGE, WNDPROC,
        },
    },
};

/// The longest text a field keeps, in characters.
const MAX_LENGTH: usize = 4000;
/// How many edits a field can take back.
const MAX_UNDO: usize = 200;
/// A second click on a field this soon after the first selects all of it.
const DOUBLE_CLICK: Duration = Duration::from_millis(450);

const WM_NULL: u32 = 0x0000;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_KEYDOWN: u32 = 0x0100;
const WM_CHAR: u32 = 0x0102;
const WM_NCLBUTTONDOWN: u32 = 0x00a1;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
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
const VK_PRIOR: usize = 0x21;
const VK_NEXT: usize = 0x22;
const VK_END: usize = 0x23;
const VK_HOME: usize = 0x24;
const VK_LEFT: usize = 0x25;
const VK_UP: usize = 0x26;
const VK_RIGHT: usize = 0x27;
const VK_DOWN: usize = 0x28;
const VK_INSERT: usize = 0x2d;
const VK_DELETE: usize = 0x2e;
const VK_A: usize = 0x41;
const VK_C: usize = 0x43;
const VK_V: usize = 0x56;
const VK_X: usize = 0x58;
const VK_Y: usize = 0x59;
const VK_Z: usize = 0x5a;
const VK_LWIN: usize = 0x5b;
const VK_RWIN: usize = 0x5c;

/// What is done with a field's text when it loses focus having changed:
/// given the field's key and its text.
pub(crate) type Commit = fn(&str, &str);

/// A key a focused field hands to the list it searches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListKey {
    Up,
    Down,
    PageUp,
    PageDown,
    /// Enter: take the option the list has marked.
    Take,
    /// Escape, or Tab: close the list.
    Close,
}

/// What gets a list's keys. It runs on Phoenix's UI thread.
pub(crate) type List = fn(ListKey);

/// What a field is, as it is focused.
#[derive(Clone, Copy, Default)]
pub(crate) struct Kind {
    /// What gets the text when the field is left having changed. With
    /// none, the text is read as it is typed, as a search is.
    pub commit: Option<Commit>,
    /// Shown as dots, and never copied.
    pub secret: bool,
    /// The list the field searches, which gets the keys that move in one.
    pub list: Option<List>,
}

/// Where a key moves the caret, or how far it deletes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

/// One line of text being edited, in characters: where the caret is, and
/// where the selection began, which is the caret when nothing is selected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Line {
    chars: Vec<char>,
    caret: usize,
    anchor: usize,
}

/// Letters and digits, spaces, and everything else: a word is a run of one.
fn class(character: char) -> u8 {
    if character.is_whitespace() {
        0
    } else if character.is_alphanumeric() || character == '_' {
        1
    } else {
        2
    }
}

impl Line {
    /// `text` with the caret at its end.
    fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let end = chars.len();
        Self { chars, caret: end, anchor: end }
    }

    fn text(&self) -> String {
        self.chars.iter().collect()
    }

    fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    fn selected(&self) -> String {
        self.chars[self.selection()].iter().collect()
    }

    /// Where `target` is from the caret.
    fn place(&self, target: Target) -> usize {
        let (at, end) = (self.caret, self.chars.len());
        match target {
            Target::Left => at.saturating_sub(1),
            Target::Right => (at + 1).min(end),
            Target::Start => 0,
            Target::End => end,
            // Back over the spaces before the caret, then the word.
            Target::WordLeft => {
                let mut at = at;
                while at > 0 && class(self.chars[at - 1]) == 0 {
                    at -= 1;
                }
                if at > 0 {
                    let kind = class(self.chars[at - 1]);
                    while at > 0 && class(self.chars[at - 1]) == kind {
                        at -= 1;
                    }
                }
                at
            }
            // Over the word at the caret, then the spaces after it.
            Target::WordRight => {
                let mut at = at;
                if at < end && class(self.chars[at]) != 0 {
                    let kind = class(self.chars[at]);
                    while at < end && class(self.chars[at]) == kind {
                        at += 1;
                    }
                }
                while at < end && class(self.chars[at]) == 0 {
                    at += 1;
                }
                at
            }
        }
    }

    /// Moves the caret; `extend` keeps the selection's start where it is.
    /// Left and Right alone leave a selection at its edge.
    fn go(&mut self, target: Target, extend: bool) {
        let selection = self.selection();
        self.caret = match target {
            Target::Left if !extend && !selection.is_empty() => selection.start,
            Target::Right if !extend && !selection.is_empty() => selection.end,
            target => self.place(target),
        };
        if !extend {
            self.anchor = self.caret;
        }
    }

    fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.chars.len();
    }

    /// Removes what is selected. Whether anything was.
    fn remove_selection(&mut self) -> bool {
        let selection = self.selection();
        self.caret = selection.start;
        self.anchor = selection.start;
        self.chars.drain(selection).next().is_some()
    }

    /// Puts `text` where the selection or the caret is, as far as the
    /// field has room. Whether the line changed.
    fn insert(&mut self, text: impl Iterator<Item = char>) -> bool {
        let removed = self.remove_selection();
        let room = MAX_LENGTH.saturating_sub(self.chars.len());
        let added: Vec<char> = text.take(room).collect();
        let count = added.len();
        self.chars.splice(self.caret..self.caret, added);
        self.caret += count;
        self.anchor = self.caret;
        removed || count > 0
    }

    /// Removes the selection, or with none from the caret to `target`.
    /// Whether the line changed.
    fn delete(&mut self, target: Target) -> bool {
        if self.selection().is_empty() {
            self.anchor = self.place(target);
        }
        self.remove_selection()
    }
}

/// What a key or character does to a field.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    Insert(char),
    /// Backspace and Delete, by a character or with Ctrl a word.
    Delete(Target),
    /// The caret moved, and with Shift the selection with it.
    Move(Target, bool),
    SelectAll,
    Copy,
    Cut,
    Paste,
    Undo,
    Redo,
    /// Escape: a field whose text is committed gets back what it held and
    /// is left; a search is emptied, and left when it is empty.
    Escape,
    /// Enter or Tab.
    Leave,
    /// A key for the list the field searches.
    List(ListKey),
    /// Taken from Phoenix, and nothing done with it.
    Nothing,
}

/// The modifier keys held with a key.
#[derive(Clone, Copy, Default)]
struct Held {
    control: bool,
    shift: bool,
}

/// What `WM_KEYDOWN` of `key` does, or `None` to pass it to Phoenix.
/// `list` is whether the field searches a list.
fn key_edit(key: usize, held: Held, list: bool) -> Option<Edit> {
    let Held { control, shift } = held;
    Some(match key {
        // Phoenix keeps track of the modifiers itself.
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_CAPITAL | VK_LWIN | VK_RWIN => return None,
        VK_UP if list => Edit::List(ListKey::Up),
        VK_DOWN if list => Edit::List(ListKey::Down),
        VK_PRIOR if list => Edit::List(ListKey::PageUp),
        VK_NEXT if list => Edit::List(ListKey::PageDown),
        VK_RETURN if list => Edit::List(ListKey::Take),
        VK_ESCAPE | VK_TAB if list => Edit::List(ListKey::Close),
        VK_BACK => Edit::Delete(if control { Target::WordLeft } else { Target::Left }),
        VK_DELETE if shift => Edit::Cut,
        VK_DELETE => Edit::Delete(if control { Target::WordRight } else { Target::Right }),
        VK_LEFT => Edit::Move(if control { Target::WordLeft } else { Target::Left }, shift),
        VK_RIGHT => Edit::Move(if control { Target::WordRight } else { Target::Right }, shift),
        VK_HOME | VK_UP | VK_PRIOR => Edit::Move(Target::Start, shift),
        VK_END | VK_DOWN | VK_NEXT => Edit::Move(Target::End, shift),
        VK_ESCAPE => Edit::Escape,
        VK_RETURN | VK_TAB => Edit::Leave,
        VK_INSERT if shift => Edit::Paste,
        VK_INSERT if control => Edit::Copy,
        VK_A if control => Edit::SelectAll,
        VK_C if control => Edit::Copy,
        VK_X if control => Edit::Cut,
        VK_V if control => Edit::Paste,
        VK_Z if control && shift => Edit::Redo,
        VK_Z if control => Edit::Undo,
        VK_Y if control => Edit::Redo,
        _ => Edit::Nothing,
    })
}

/// The clipboard, as an edit uses it.
trait Clipboard {
    fn text(&mut self) -> Option<String>;
    fn set(&mut self, text: &str);
}

struct Desktop;

impl Clipboard for Desktop {
    fn text(&mut self) -> Option<String> {
        crate::desktop::clipboard_text().map(|text| text.to_string())
    }

    fn set(&mut self, text: &str) {
        crate::desktop::set_clipboard_text(crate::window::handle(), text);
    }
}

/// The field that has the keyboard.
struct Focused {
    key: String,
    kind: Kind,
    /// Its text when it was focused.
    before: String,
    line: Line,
    undo: Vec<Line>,
    redo: Vec<Line>,
    /// Whether the last edit typed a character: a run of them is taken
    /// back together.
    typing: bool,
    /// The first character shown, where the text is longer than the field.
    first: usize,
}

/// What an edit did.
#[derive(Debug, Default, PartialEq, Eq)]
struct Done {
    /// The text or the caret is not what it was: the field is drawn again.
    shown: bool,
    /// The field is left.
    leave: bool,
    list: Option<ListKey>,
}

impl Focused {
    fn new(key: &str, kind: Kind, text: &str) -> Self {
        Self {
            key: key.to_owned(),
            kind,
            before: text.to_owned(),
            line: Line::new(text),
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            first: 0,
        }
    }

    /// Runs `change` on the line, keeping what it was if it changed.
    fn change(&mut self, typing: bool, change: impl FnOnce(&mut Line) -> bool) {
        let before = self.line.clone();
        if !change(&mut self.line) {
            return;
        }
        // A run of typed characters is one step back.
        if !(typing && self.typing) {
            self.undo.push(before);
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.typing = typing;
    }

    fn apply(&mut self, edit: &Edit, clipboard: &mut dyn Clipboard) -> Done {
        let before = self.line.clone();
        let mut done = Done::default();
        match edit {
            Edit::Insert(character) => {
                self.change(true, |line| line.insert(std::iter::once(*character)));
            }
            Edit::Delete(target) => {
                // A secret has no words to stop at.
                let target = match target {
                    Target::WordLeft if self.kind.secret => Target::Start,
                    Target::WordRight if self.kind.secret => Target::End,
                    target => *target,
                };
                self.change(false, |line| line.delete(target));
            }
            Edit::Move(target, extend) => {
                let target = match target {
                    Target::WordLeft if self.kind.secret => Target::Start,
                    Target::WordRight if self.kind.secret => Target::End,
                    target => *target,
                };
                self.line.go(target, *extend);
                self.typing = false;
            }
            Edit::SelectAll => {
                self.line.select_all();
                self.typing = false;
            }
            Edit::Copy | Edit::Cut => {
                if !self.kind.secret && !self.line.selection().is_empty() {
                    clipboard.set(&self.line.selected());
                    if *edit == Edit::Cut {
                        self.change(false, Line::remove_selection);
                    }
                }
            }
            Edit::Paste => {
                // One line: a field holds no line breaks.
                let pasted = clipboard.text().unwrap_or_default();
                let line = pasted.split(['\r', '\n']).map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ");
                self.change(false, |text| text.insert(line.chars().filter(|character| !character.is_control())));
            }
            Edit::Undo => {
                if let Some(earlier) = self.undo.pop() {
                    self.redo.push(std::mem::replace(&mut self.line, earlier));
                }
                self.typing = false;
            }
            Edit::Redo => {
                if let Some(later) = self.redo.pop() {
                    self.undo.push(std::mem::replace(&mut self.line, later));
                }
                self.typing = false;
            }
            Edit::Escape => {
                if self.kind.commit.is_some() {
                    self.line = Line::new(&self.before);
                    done.leave = true;
                } else if self.line.chars.is_empty() {
                    done.leave = true;
                } else {
                    self.change(false, |line| {
                        line.select_all();
                        line.remove_selection()
                    });
                }
            }
            Edit::Leave => done.leave = true,
            Edit::List(key) => done.list = Some(*key),
            Edit::Nothing => {}
        }
        done.shown = self.line != before;
        done
    }
}

#[derive(Default)]
struct State {
    focused: Option<Focused>,
    texts: HashMap<String, String>,
    /// The first half of a character outside the Basic Multilingual Plane,
    /// waiting for its second.
    high: Option<u16>,
    /// The field last clicked, and when: a second click selects its text.
    clicked: Option<(String, Instant)>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Phoenix's window procedure, once a field has wired this one in front.
static WINDOW_PROC: AtomicUsize = AtomicUsize::new(0);
/// What is told of a mouse button pressed and let go in the window, each
/// with whether the left button was let go; for a list that closes when a
/// click lands outside it.
static CLICKS: Mutex<Option<fn(bool)>> = Mutex::new(None);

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
        if let Some(focused) = state.focused.as_mut().filter(|focused| focused.key == key) {
            focused.line = Line::default();
            focused.undo.clear();
            focused.redo.clear();
            focused.first = 0;
        }
    });
}

/// Sets the field's text, as a plugin's page publishes it. A focused field
/// keeps what is being typed.
pub(crate) fn set_text(key: &str, text: &str) {
    with(|state| {
        if state.focused.as_ref().is_none_or(|focused| focused.key != key) {
            state.texts.insert(key.to_owned(), text.to_owned());
        }
    });
}

/// Whether the field takes the keys typed now.
pub(crate) fn is_focused(key: &str) -> bool {
    with(|state| state.focused.as_ref().is_some_and(|focused| focused.key == key))
}

/// About how wide Phoenix draws `character`, in pixels at its usual size:
/// enough to tell which part of a long text fits a field.
fn advance(character: char) -> f32 {
    match character {
        '•' => 7.0,
        'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 4.5,
        ' ' | 'f' | 't' | 'r' | '(' | ')' | '[' | ']' | '-' | '"' | '/' | '\\' => 6.0,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 14.0,
        character if character.is_ascii_uppercase() => 11.0,
        character if character.is_ascii() => 9.5,
        // East Asian characters and emoji are a full square.
        character if u32::from(character) >= 0x1100 => 17.0,
        _ => 10.0,
    }
}

/// The first character to show of `chars` so that the caret is in a field
/// with `room` pixels for text, having shown from `first` before: the
/// text stays where it is while the caret is in view.
fn scrolled(chars: &[char], caret: usize, first: usize, room: f32, secret: bool) -> usize {
    let width = |range: Range<usize>| -> f32 {
        if secret { range.len() as f32 * advance('•') } else { chars[range].iter().map(|&character| advance(character)).sum() }
    };
    let mut first = first.min(caret);
    while first < caret && width(first..caret) > room {
        first += 1;
    }
    // Room left after the text's end is given back to its start.
    while first > 0 && width(first - 1..chars.len()) <= room {
        first -= 1;
    }
    first
}

/// A field as it is drawn: what of its text is shown, split around the
/// selection, and whether the caret is.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct View {
    pub focused: bool,
    /// Whether the field holds no text at all.
    pub empty: bool,
    /// The text before the selection or the caret, from the first
    /// character shown.
    pub before: String,
    pub selected: String,
    pub after: String,
}

/// The longest text drawn after the caret: the rest is past the field's
/// edge.
const SHOWN_AFTER: usize = 160;

/// How `key` is drawn in a field with `room` pixels for its text.
pub(crate) fn view(key: &str, room: f32, secret: bool) -> View {
    let shown = |chars: &[char]| -> String {
        if secret { "•".repeat(chars.len()) } else { chars.iter().collect() }
    };
    with(|state| match state.focused.as_mut().filter(|focused| focused.key == key) {
        Some(focused) => {
            let line = &focused.line;
            focused.first = scrolled(&line.chars, line.caret, focused.first, room, secret);
            let selection = line.selection();
            // A selection that began before what is shown is shown from there.
            let from = selection.start.max(focused.first);
            let end = (selection.end + SHOWN_AFTER).min(line.chars.len());
            View {
                focused: true,
                empty: line.chars.is_empty(),
                before: shown(&line.chars[focused.first..from]),
                selected: shown(&line.chars[from..selection.end]),
                after: shown(&line.chars[selection.end..end]),
            }
        }
        None => {
            let chars: Vec<char> = state.texts.get(key).map(|text| text.chars().take(SHOWN_AFTER).collect()).unwrap_or_default();
            View { focused: false, empty: chars.is_empty(), before: shown(&chars), ..View::default() }
        }
    })
}

/// Focuses the field, leaving any other. Runs on Phoenix's UI thread, from
/// the field's click: a second click soon after the first selects all of
/// its text.
pub(crate) fn focus(key: &str, kind: Kind) {
    if !wire() {
        crate::log("settings", "WARN", "a text field cannot take the keyboard");
        return;
    }
    blur();
    with(|state| {
        let text = state.texts.get(key).cloned().unwrap_or_default();
        let mut focused = Focused::new(key, kind, &text);
        let again = state.clicked.take().is_some_and(|(clicked, at)| clicked == key && at.elapsed() < DOUBLE_CLICK);
        if again {
            focused.line.select_all();
        } else {
            state.clicked = Some((key.to_owned(), Instant::now()));
        }
        state.focused = Some(focused);
        state.high = None;
    });
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// Leaves the focused field, if one is, committing its text if it changed.
pub(crate) fn blur() {
    let left = with(|state| {
        let focused = state.focused.take()?;
        let text = focused.line.text();
        state.texts.insert(focused.key.clone(), text.clone());
        Some((focused.key, focused.kind.commit, focused.before, text))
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

/// How far above the window's bottom edge the left button was last
/// pressed, in the pixels pages are laid out in; `i32::MAX` until known.
static ROOM_BELOW: AtomicI32 = AtomicI32::new(i32::MAX);

/// Listens to Phoenix's window from now on, so that the click that opens
/// a dropdown is already seen. `false` where it cannot be listened to.
pub(crate) fn ready() -> bool {
    wire()
}

/// How much of the window is below where the left button was last
/// pressed: what a list that opens under the thing clicked has room in.
pub(crate) fn room_below_click() -> Option<f32> {
    let room = ROOM_BELOW.load(Ordering::Acquire);
    (room != i32::MAX).then_some(room as f32)
}

/// Notes where in `window` the left button went down.
fn note_press(window: HWND, lparam: LPARAM) {
    // The pointer's place down the window, in the high word.
    let y = i32::from((lparam >> 16) as i16);
    let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: reads the size and the scale of the window whose message
    // this is, on its own thread.
    let (known, dpi) = unsafe { (GetClientRect(window, &raw mut client) != 0, GetDpiForWindow(window)) };
    let room = if known && dpi != 0 { (client.bottom - y) * 96 / dpi as i32 } else { i32::MAX };
    ROOM_BELOW.store(room, Ordering::Release);
}

/// Has `told` hear of every mouse button pressed in Phoenix's window
/// (`false`) and of the left one let go (`true`, after Phoenix has dealt
/// with the click). `false` where the window cannot be listened to.
pub(crate) fn watch_clicks(told: fn(bool)) -> bool {
    if !wire() {
        return false;
    }
    *CLICKS.lock().unwrap_or_else(PoisonError::into_inner) = Some(told);
    true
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
    // SAFETY: a hook on this thread's own messages; `key_hook` passes on
    // every message the focused field does not take.
    let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(key_hook), std::ptr::null_mut(), GetCurrentThreadId()) };
    if hook.is_null() {
        crate::log("settings", "WARN", "a text field gets only the keys Phoenix has no use for");
    }
    true
}

/// What the focused field does with a key press, done: `false` when no
/// field is focused, and for a key that types, which is left to become
/// its character.
fn key_down(key: usize) -> bool {
    let Some(list) = with(|state| state.focused.as_ref().map(|focused| focused.kind.list.is_some())) else {
        return false;
    };
    // AltGr is Ctrl and Alt together, and types a character.
    let control = held(VK_CONTROL) && !held(VK_MENU);
    match key_edit(key, Held { control, shift: held(VK_SHIFT) }, list) {
        None | Some(Edit::Nothing) => false,
        Some(edit) => {
            edit_focused(edit);
            true
        }
    }
}

/// A message Phoenix's UI thread takes from its queue. Phoenix asks its
/// own key bindings about a key press before its window is given it, and
/// one that is bound (Ctrl+A, Ctrl+V, Escape) never reaches the window:
/// so the focused field's keys are taken here, ahead of Phoenix, which
/// does not see them.
unsafe extern "system" fn key_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Only a message taken from the queue, not one only looked at.
    if code >= 0 && wparam == PM_REMOVE as usize && lparam != 0 {
        // SAFETY: for WH_GETMESSAGE, `lparam` is the message taken, which
        // the hook may change.
        let message = unsafe { &mut *(lparam as *mut MSG) };
        if message.message == WM_KEYDOWN && std::panic::catch_unwind(|| key_down(message.wParam)).unwrap_or(false) {
            message.message = WM_NULL;
        }
    }
    // SAFETY: passes the message on to any other hook.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Applies `edit` to the focused field.
fn edit_focused(edit: Edit) {
    let done = with(|state| {
        let focused = state.focused.as_mut()?;
        let done = focused.apply(&edit, &mut Desktop);
        if done.shown {
            // Read as it is typed, by a search.
            state.texts.insert(focused.key.clone(), focused.line.text());
        }
        Some((done, focused.kind.list))
    });
    let Some((done, list)) = done else { return };
    if done.leave {
        blur();
    } else if done.shown {
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
    if let (Some(key), Some(list)) = (done.list, list) {
        list(key);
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

/// Whether `key` is held, on the thread whose messages these are; under
/// a test, as the test says.
fn held(key: usize) -> bool {
    crate::shortcuts::held(key as u16)
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let pressed = matches!(message, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_NCLBUTTONDOWN);
    if message == WM_LBUTTONDOWN {
        note_press(window, lparam);
    }
    let list = with(|state| state.focused.as_ref().map(|focused| focused.kind.list.is_some()));
    if let Some(list) = list {
        let taken = std::panic::catch_unwind(|| match message {
            // What `key_hook` left: a key that types, which Phoenix is
            // not to act on, or any key where the hook could not be set.
            WM_KEYDOWN => {
                // AltGr is Ctrl and Alt together, and types a character.
                let control = held(VK_CONTROL) && !held(VK_MENU);
                key_edit(wparam, Held { control, shift: held(VK_SHIFT) }, list).map(edit_focused).is_some()
            }
            WM_CHAR => {
                type_unit(wparam as u16);
                true
            }
            WM_KILLFOCUS => {
                blur();
                false
            }
            _ if pressed => {
                blur();
                false
            }
            _ => false,
        });
        if matches!(taken, Ok(true)) {
            return 0;
        }
    }
    let told = if pressed || message == WM_LBUTTONUP { *CLICKS.lock().unwrap_or_else(PoisonError::into_inner) } else { None };
    if let (Some(told), true) = (told, pressed) {
        let _ = std::panic::catch_unwind(|| told(false));
    }
    let previous = WINDOW_PROC.load(Ordering::Acquire);
    // SAFETY: the procedure this one replaced, with the message as received.
    let result = unsafe { CallWindowProcW(std::mem::transmute::<usize, WNDPROC>(previous), window, message, wparam, lparam) };
    if let (Some(told), WM_LBUTTONUP) = (told, message) {
        let _ = std::panic::catch_unwind(|| told(true));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clipboard that holds what a test gave it.
    struct Kept(Option<String>);

    impl Clipboard for Kept {
        fn text(&mut self) -> Option<String> {
            self.0.clone()
        }

        fn set(&mut self, text: &str) {
            self.0 = Some(text.to_owned());
        }
    }

    const SEARCH: Kind = Kind { commit: None, secret: false, list: None };

    fn value() -> Kind {
        Kind { commit: Some(|_, _| {}), secret: false, list: None }
    }

    /// `text` after `edits`, with the caret shown as `|` and a selection
    /// between `[` and `]`.
    fn edited(text: &str, edits: &[Edit]) -> String {
        let mut field = Focused::new("field", SEARCH, text);
        let mut clipboard = Kept(Some("  first line\r\nsecond\tline \n".to_owned()));
        for edit in edits {
            field.apply(edit, &mut clipboard);
        }
        marked(&field.line)
    }

    fn marked(line: &Line) -> String {
        let selection = line.selection();
        let piece = |range: Range<usize>| line.chars[range].iter().collect::<String>();
        if selection.is_empty() {
            format!("{}|{}", piece(0..line.caret), piece(line.caret..line.chars.len()))
        } else {
            format!("{}[{}]{}", piece(0..selection.start), piece(selection.clone()), piece(selection.end..line.chars.len()))
        }
    }

    use Target::{End, Left, Right, Start, WordLeft, WordRight};

    #[test]
    fn typing_goes_where_the_caret_is() {
        assert_eq!(edited("tran", &[Edit::Insert('s')]), "trans|");
        assert_eq!(edited("tans", &[Edit::Move(Start, false), Edit::Move(Right, false), Edit::Insert('r')]), "tr|ans");
        assert_eq!(edited("ab", &[Edit::Move(Left, false), Edit::Move(Left, false), Edit::Move(Left, false)]), "|ab");
        assert_eq!(edited("ab", &[Edit::Move(Start, false), Edit::Move(End, false)]), "ab|");
    }

    #[test]
    fn the_caret_moves_by_words() {
        assert_eq!(edited("hide the messages  ", &[Edit::Move(WordLeft, false)]), "hide the |messages  ");
        assert_eq!(edited("hide the messages", &[Edit::Move(Start, false), Edit::Move(WordRight, false)]), "hide |the messages");
        assert_eq!(edited("a-b", &[Edit::Move(WordLeft, false), Edit::Move(WordLeft, false)]), "a|-b");
    }

    #[test]
    fn a_selection_is_made_replaced_and_left() {
        assert_eq!(edited("one two", &[Edit::Move(WordLeft, true)]), "one [two]");
        assert_eq!(edited("one two", &[Edit::Move(WordLeft, true), Edit::Insert('x')]), "one x|");
        assert_eq!(edited("one two", &[Edit::SelectAll]), "[one two]");
        assert_eq!(edited("one two", &[Edit::SelectAll, Edit::Delete(Left)]), "|");
        // Left and Right alone go to the selection's edges.
        assert_eq!(edited("one two", &[Edit::SelectAll, Edit::Move(Left, false)]), "|one two");
        assert_eq!(edited("one two", &[Edit::Move(WordLeft, true), Edit::Move(Right, false)]), "one two|");
    }

    #[test]
    fn keys_delete_on_either_side() {
        assert_eq!(edited("trans", &[Edit::Delete(Left)]), "tran|");
        assert_eq!(edited("", &[Edit::Delete(Left)]), "|");
        assert_eq!(edited("trans", &[Edit::Move(Start, false), Edit::Delete(Right)]), "|rans");
        assert_eq!(edited("hide the messages  ", &[Edit::Delete(WordLeft)]), "hide the |");
        assert_eq!(edited("word", &[Edit::Delete(WordLeft)]), "|");
        assert_eq!(edited("one two", &[Edit::Move(Start, false), Edit::Delete(WordRight)]), "|two");
    }

    #[test]
    fn the_clipboard_is_copied_to_and_pasted_from() {
        // Pasted lines are joined into one, without control characters.
        assert_eq!(edited("a ", &[Edit::Paste]), "a first line secondline|");
        assert_eq!(edited("one two", &[Edit::Move(WordLeft, true), Edit::Paste]), "one first line secondline|");
        assert_eq!(edited("one two", &[Edit::Move(WordLeft, true), Edit::Cut, Edit::Move(Start, false), Edit::Paste]), "two|one ");
        assert_eq!(edited("one two", &[Edit::Move(WordLeft, true), Edit::Copy, Edit::Move(End, false), Edit::Paste]), "one twotwo|");
        // With nothing selected, the clipboard is left as it was.
        let mut field = Focused::new("field", SEARCH, "kept");
        let mut clipboard = Kept(Some("before".into()));
        field.apply(&Edit::Copy, &mut clipboard);
        field.apply(&Edit::Cut, &mut clipboard);
        assert_eq!((clipboard.0.as_deref(), marked(&field.line).as_str()), (Some("before"), "kept|"));
    }

    #[test]
    fn a_secret_is_never_copied() {
        let mut field = Focused::new("field", Kind { secret: true, ..SEARCH }, "key one");
        let mut clipboard = Kept(None);
        field.apply(&Edit::SelectAll, &mut clipboard);
        field.apply(&Edit::Copy, &mut clipboard);
        field.apply(&Edit::Cut, &mut clipboard);
        assert_eq!((clipboard.0.as_deref(), marked(&field.line).as_str()), (None, "[key one]"));
        // And has no words to stop at.
        field.apply(&Edit::Move(End, false), &mut clipboard);
        field.apply(&Edit::Delete(WordLeft), &mut clipboard);
        assert_eq!(marked(&field.line), "|");
    }

    #[test]
    fn edits_are_taken_back_and_made_again() {
        let typed = [Edit::Insert('a'), Edit::Insert('b'), Edit::Insert('c')];
        // A run of typed characters is one step.
        assert_eq!(edited("x ", &[&typed[..], &[Edit::Undo]].concat()), "x |");
        assert_eq!(edited("x ", &[&typed[..], &[Edit::Undo, Edit::Redo]].concat()), "x abc|");
        assert_eq!(edited("one two", &[Edit::Delete(WordLeft), Edit::Delete(WordLeft), Edit::Undo]), "one |");
        assert_eq!(edited("one", &[Edit::Undo, Edit::Redo]), "one|");
        // A new edit forgets what was taken back.
        assert_eq!(edited("one", &[Edit::Delete(Left), Edit::Undo, Edit::Insert('s'), Edit::Redo]), "ones|");
    }

    #[test]
    fn escape_empties_a_search_and_gives_a_value_back() {
        let mut search = Focused::new("field", SEARCH, "text");
        let done = search.apply(&Edit::Escape, &mut Kept(None));
        assert_eq!((marked(&search.line).as_str(), done.leave), ("|", false));
        assert!(search.apply(&Edit::Escape, &mut Kept(None)).leave);
        // Emptying it can be taken back.
        search.apply(&Edit::Undo, &mut Kept(None));
        assert_eq!(search.line.text(), "text");

        let mut field = Focused::new("field", value(), "kept");
        field.apply(&Edit::Insert('x'), &mut Kept(None));
        let done = field.apply(&Edit::Escape, &mut Kept(None));
        assert_eq!((field.line.text().as_str(), done.leave), ("kept", true));
        assert!(field.apply(&Edit::Leave, &mut Kept(None)).leave);
    }

    #[test]
    fn a_field_holds_at_most_its_length() {
        let mut field = Focused::new("field", SEARCH, &"x".repeat(MAX_LENGTH));
        let mut clipboard = Kept(Some("more".into()));
        assert!(!field.apply(&Edit::Insert('y'), &mut clipboard).shown);
        assert!(!field.apply(&Edit::Paste, &mut clipboard).shown);
        assert_eq!(field.line.chars.len(), MAX_LENGTH);
        // What is selected makes room.
        field.apply(&Edit::Move(Left, true), &mut clipboard);
        field.apply(&Edit::Paste, &mut clipboard);
        assert_eq!((field.line.chars.len(), field.line.chars[MAX_LENGTH - 1]), (MAX_LENGTH, 'm'));
    }

    #[test]
    fn keys_are_edits_and_modifiers_reach_phoenix() {
        let (plain, control, shift) = (Held::default(), Held { control: true, shift: false }, Held { control: false, shift: true });
        for modifier in [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN] {
            assert_eq!(key_edit(modifier, control, false), None);
        }
        assert_eq!(key_edit(VK_V, control, false), Some(Edit::Paste));
        assert_eq!(key_edit(VK_V, plain, false), Some(Edit::Nothing));
        assert_eq!(key_edit(VK_INSERT, shift, false), Some(Edit::Paste));
        assert_eq!(key_edit(VK_A, control, false), Some(Edit::SelectAll));
        assert_eq!(key_edit(VK_Z, Held { control: true, shift: true }, false), Some(Edit::Redo));
        assert_eq!(key_edit(VK_BACK, control, false), Some(Edit::Delete(WordLeft)));
        assert_eq!(key_edit(VK_DELETE, plain, false), Some(Edit::Delete(Right)));
        assert_eq!(key_edit(VK_LEFT, shift, false), Some(Edit::Move(Left, true)));
        assert_eq!(key_edit(VK_RIGHT, control, false), Some(Edit::Move(WordRight, false)));
        assert_eq!(key_edit(VK_HOME, shift, false), Some(Edit::Move(Start, true)));
        assert_eq!(key_edit(VK_ESCAPE, plain, false), Some(Edit::Escape));
        assert_eq!(key_edit(0x4b, control, false), Some(Edit::Nothing));
        // A field that searches a list gives it the keys that move in one.
        assert_eq!(key_edit(VK_DOWN, plain, true), Some(Edit::List(ListKey::Down)));
        assert_eq!(key_edit(VK_RETURN, plain, true), Some(Edit::List(ListKey::Take)));
        assert_eq!(key_edit(VK_ESCAPE, plain, true), Some(Edit::List(ListKey::Close)));
        assert_eq!(key_edit(VK_DOWN, plain, false), Some(Edit::Move(End, false)));
        assert_eq!(key_edit(VK_LEFT, plain, true), Some(Edit::Move(Left, false)));
    }

    #[test]
    fn a_long_text_is_shown_around_its_caret() {
        let chars: Vec<char> = "0123456789".repeat(10).chars().collect();
        let room = 20.0 * advance('0');
        // The end is shown while it is typed at.
        let first = scrolled(&chars, 100, 0, room, false);
        assert_eq!(first, 80);
        // The text stays where it is while the caret moves in view.
        assert_eq!(scrolled(&chars, 90, first, room, false), 80);
        // It follows the caret out of view, a character at a time.
        assert_eq!(scrolled(&chars, 79, first, room, false), 79);
        assert_eq!(scrolled(&chars, 0, first, room, false), 0);
        // Room after the end goes back to the start.
        assert_eq!(scrolled(&chars[..90], 90, 80, room, false), 70);
        assert_eq!(scrolled(&chars[..5], 5, 3, room, false), 0);
        // Dots are all as wide as each other.
        assert_eq!(scrolled(&chars, 100, 0, 10.0 * advance('•'), true), 90);
    }
}
