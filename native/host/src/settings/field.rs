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
//! What an input method makes of the keys it takes (a word composed from
//! several, an emoji from Windows' panel) comes as a finished composition,
//! which the window procedure reads and types as well. Phoenix takes the
//! input method from its window whenever none of its own text boxes has
//! the keyboard, so a field here gives the window it back while it has the
//! keyboard, and takes it away again after; a secret never gets one.
//! A field loses focus to any mouse button pressed in the window outside
//! it, to the window losing focus, and to Escape, Enter and Tab.
//!
//! The mouse works in a field as in any other. Phoenix says where it laid
//! the field and its text out ([`super::placed`]), and the text is measured
//! in Phoenix's font, so a click puts the caret between the characters it
//! landed between, a second selects the word there and a third everything,
//! and the button held and moved selects from where it went down. A field
//! that does not have the keyboard gets it from its button's click, when
//! the button is let go: the caret, or what was dragged over, is placed
//! then. Where Phoenix's layout cannot be asked, a click focuses the field
//! with the caret at its end, and a second selects all of it.
//!
//! A dropdown's list borrows the keyboard the same way: its search field
//! is focused with a [`List`], which gets the keys that move through a
//! list instead of through the text.
//!
//! A window a plugin asks for a line of text in is the host's own drawing,
//! not a page: its field is an [`Entry`], edited the same way.

use std::{
    collections::HashMap,
    ops::Range,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicI32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use super::placed::{self, What};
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
/// How far apart two presses can be and still be one double click, and how
/// far the mouse moves with the button down before it is a drag, in the
/// pixels pages are laid out in.
const NEAR: f32 = 4.0;
/// How wide the caret is drawn, which is how far it pushes the text after
/// it along.
pub(crate) const BAR: f32 = 2.0;

const WM_NULL: u32 = 0x0000;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_KEYDOWN: u32 = 0x0100;
const WM_CHAR: u32 = 0x0102;
const WM_IME_COMPOSITION: u32 = 0x010f;
/// The flag of a `WM_IME_COMPOSITION` that has finished text, and the
/// index that text is read with.
const GCS_RESULTSTR: u32 = 0x0800;
const WM_NCLBUTTONDOWN: u32 = 0x00a1;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MOUSEWHEEL: u32 = 0x020a;
const WM_XBUTTONDOWN: u32 = 0x020b;
const WM_XBUTTONUP: u32 = 0x020c;
thread_local! {
    static NAV_BUTTON: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
const WM_MOUSELEAVE: u32 = 0x02a3;
/// The left button, among the buttons a mouse message says are down.
const MK_LBUTTON: usize = 0x0001;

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

/// The word the character at `at` is in: the run of its kind around it.
pub(crate) fn word_at(chars: &[char], at: usize) -> Range<usize> {
    let Some(last) = chars.len().checked_sub(1) else { return 0..0 };
    let at = at.min(last);
    let kind = class(chars[at]);
    let start = (0..at).rev().find(|&before| class(chars[before]) != kind).map_or(0, |before| before + 1);
    let end = (at..chars.len()).find(|&after| class(chars[after]) != kind).unwrap_or(chars.len());
    start..end
}

/// Presses of the left button, for telling a double and a triple click: when
/// and where the last was, and which of a run of quick ones.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Presses(Option<(Instant, f32, f32, u8)>);

impl Presses {
    /// A press at a point: 1, or 2 and 3 for the second and third of a run.
    pub(crate) fn count(&mut self, x: f32, y: f32) -> u8 {
        let count = match self.0 {
            Some((at, before_x, before_y, count))
                if at.elapsed() < DOUBLE_CLICK && (before_x - x).abs() < NEAR && (before_y - y).abs() < NEAR =>
            {
                count % 3 + 1
            }
            _ => 1,
        };
        self.0 = Some((Instant::now(), x, y, count));
        count
    }

    /// A press at a point that is the first of its run.
    fn first(point: Option<(f32, f32)>) -> Self {
        Self(point.map(|(x, y)| (Instant::now(), x, y, 1)))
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
    fn set(&mut self, text: &str) -> bool;
}

struct Desktop;

impl Clipboard for Desktop {
    fn text(&mut self) -> Option<String> {
        crate::desktop::clipboard_text().map(|text| text.to_string())
    }

    fn set(&mut self, text: &str) -> bool {
        crate::desktop::set_clipboard_text(crate::window::handle(), text)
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
                    if clipboard.set(&self.line.selected()) && *edit == Edit::Cut {
                        self.change(false, Line::remove_selection);
                    }
                }
            }
            Edit::Paste => {
                // One line: a field holds no line breaks.
                let Some(pasted) = clipboard.text() else {
                    return done;
                };
                let line = pasted.split(['\r', '\n']).map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ");
                let chars = line.chars().filter(|character| !character.is_control());
                if chars.clone().next().is_some() {
                    self.change(false, |text| text.insert(chars));
                }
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

/// A line of text typed in a window the host draws itself
/// (`overlay/plugin_window.rs`), not on a page: edited as a focused field
/// is, and measured as that window draws it.
pub(crate) struct Entry {
    focused: Focused,
    /// Where each character is drawn from, and the last to.
    edges: Vec<f32>,
    measure: fn(&str) -> Vec<f32>,
    /// How much of the text there is room for.
    room: f32,
    presses: Presses,
    /// The button is still down from a press in the text.
    dragging: bool,
}

/// An [`Entry`] as it is drawn, in pixels from where its text starts.
#[derive(Debug, PartialEq)]
pub(crate) struct Seen {
    pub(crate) text: String,
    pub(crate) caret: f32,
    /// Where what is selected starts and ends, if anything is.
    pub(crate) selected: Option<(f32, f32)>,
}

impl Entry {
    /// An empty one; `measure` gives where each character of a text is drawn
    /// from, and the last to.
    pub(crate) fn new(measure: fn(&str) -> Vec<f32>) -> Self {
        let focused = Focused::new("", Kind::default(), "");
        Self { focused, edges: measure(""), measure, room: 0.0, presses: Presses::default(), dragging: false }
    }

    pub(crate) fn text(&self) -> String {
        self.focused.line.text()
    }

    /// Has the text shown in `room` pixels.
    pub(crate) fn fit(&mut self, room: f32) {
        self.room = room;
        self.follow();
    }

    /// Keeps the caret in view.
    fn follow(&mut self) {
        let line = &self.focused.line;
        let edges = &self.edges;
        self.focused.first =
            scrolled(line.chars.len(), line.caret, self.focused.first, self.room, |range| edges[range.end] - edges[range.start]);
    }

    /// A key, by its name in a surface's events. `None` for one that does
    /// not edit, else whether anything changed.
    pub(crate) fn key(&mut self, key: &str, control: bool, shift: bool) -> Option<bool> {
        self.key_with(key, control, shift, &mut Desktop)
    }

    fn key_with(&mut self, key: &str, control: bool, shift: bool, clipboard: &mut dyn Clipboard) -> Option<bool> {
        let code = crate::shortcuts::key_code(key)?;
        match key_edit(code.into(), Held { control, shift }, false)? {
            Edit::Escape | Edit::Leave | Edit::Nothing => None,
            edit => Some(self.apply(&edit, clipboard)),
        }
    }

    /// Characters typed. Whether anything changed.
    pub(crate) fn typed(&mut self, text: &str) -> bool {
        let mut changed = false;
        for character in text.chars().filter(|character| !character.is_control()) {
            changed |= self.apply(&Edit::Insert(character), &mut Desktop);
        }
        changed
    }

    fn apply(&mut self, edit: &Edit, clipboard: &mut dyn Clipboard) -> bool {
        let changed = self.focused.apply(edit, clipboard).shown;
        if changed {
            self.edges = (self.measure)(&self.focused.line.text());
            self.follow();
        }
        changed
    }

    /// The place between two characters nearest to `x`, and the character
    /// `x` is on.
    fn pointed(&self, x: f32) -> (usize, usize) {
        let count = self.focused.line.chars.len();
        let x = x + self.edges[self.focused.first];
        let on = (0..count).rev().find(|&at| self.edges[at] <= x).unwrap_or(0);
        let nearest = if count > 0 && x > (self.edges[on] + self.edges[on + 1]) / 2.0 { on + 1 } else { on };
        (nearest, on)
    }

    /// The button pressed `x` pixels into the text, `y` down the window:
    /// the caret goes there, and with Shift what is between is selected; a
    /// second quick press selects the word, a third all.
    pub(crate) fn press(&mut self, x: f32, y: f32, shift: bool) {
        let count = self.presses.count(x, y);
        let (nearest, on) = self.pointed(x);
        let line = &mut self.focused.line;
        match count {
            1 => {
                line.caret = nearest;
                if !shift {
                    line.anchor = nearest;
                }
            }
            2 => {
                let word = word_at(&line.chars, on);
                (line.anchor, line.caret) = (word.start, word.end);
            }
            _ => line.select_all(),
        }
        self.focused.typing = false;
        self.dragging = count == 1;
        self.follow();
    }

    /// The mouse moved with the button still down: what is selected reaches
    /// to there. `None` when the press was not in the text.
    pub(crate) fn drag(&mut self, x: f32) -> Option<bool> {
        if !self.dragging {
            return None;
        }
        // Past the start of what is shown is the character before it.
        let first = self.focused.first;
        let to = if x < 0.0 && first > 0 { first - 1 } else { self.pointed(x).0 };
        let moved = std::mem::replace(&mut self.focused.line.caret, to) != to;
        self.follow();
        Some(moved)
    }

    pub(crate) fn release(&mut self) {
        self.dragging = false;
    }

    pub(crate) fn seen(&self) -> Seen {
        let (line, first) = (&self.focused.line, self.focused.first);
        let from = self.edges[first];
        let last = (first..line.chars.len()).take_while(|&at| self.edges[at + 1] - from <= self.room).last().map_or(first, |at| at + 1);
        let place = |at: usize| (self.edges[at] - from).clamp(0.0, self.room);
        let selection = line.selection();
        Seen {
            text: line.chars[first..last].iter().collect(),
            caret: place(line.caret),
            selected: (!selection.is_empty()).then(|| (place(selection.start), place(selection.end))),
        }
    }
}

/// What was last drawn of a field's text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Drawn {
    /// Which character of the text is the first drawn.
    first: usize,
    /// The text drawn from there, as it is drawn.
    text: String,
    /// How many characters are drawn before the caret, where one is.
    bar: Option<usize>,
}

#[derive(Default)]
struct State {
    focused: Option<Focused>,
    texts: HashMap<String, String>,
    /// The first half of a character outside the Basic Multilingual Plane,
    /// waiting for its second.
    high: Option<u16>,
    /// The field last clicked, and when: a second click selects its text,
    /// where a click cannot be placed in it.
    clicked: Option<(String, Instant)>,
    /// What each field last drew, for placing the mouse in it.
    drawn: HashMap<String, Drawn>,
    /// Where the left button last went down, and where it was let go
    /// since, in the pixels pages are laid out in.
    pressed: Option<(f32, f32)>,
    released: Option<(f32, f32)>,
    /// The press before, and which of a run of quick ones it was.
    clicks: Presses,
    /// The focused field took the last press: its click, when the button
    /// is let go, is not a new focus.
    took: bool,
    /// The button is still down from that press: moving it selects.
    dragging: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Phoenix's window procedure, once a field has wired this one in front.
static WINDOW_PROC: AtomicUsize = AtomicUsize::new(0);
/// What is told of a mouse button pressed and let go in the window, each
/// with whether the left button was let go; for a list that closes when a
/// click lands outside it.
static CLICKS: Mutex<Option<fn(bool)>> = Mutex::new(None);

/// What the mouse did in Phoenix's window, besides its buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mouse {
    /// It is at this point, in the pixels pages are laid out in.
    Moved(f32, f32),
    /// It left the window.
    Left,
    /// Its wheel turned.
    Wheeled,
}

/// What is told of the mouse; for a list that marks the option under it, and
/// cards that light.
static MOUSE: Mutex<Vec<fn(Mouse)>> = Mutex::new(Vec::new());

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

/// About how wide Phoenix draws `chars`, as dots for a `secret`.
fn guessed(chars: &[char], secret: bool) -> f32 {
    if secret { chars.len() as f32 * advance('•') } else { chars.iter().map(|&character| advance(character)).sum() }
}

/// The first character to show of `count` so that the caret is in a field
/// with `room` pixels for text, having shown from `first` before: the
/// text stays where it is while the caret is in view. `width` says how wide
/// some of the characters are.
fn scrolled(count: usize, caret: usize, first: usize, room: f32, width: impl Fn(Range<usize>) -> f32) -> usize {
    let mut first = first.min(caret);
    while first < caret && width(first..caret) > room {
        first += 1;
    }
    // Room left after the text's end is given back to its start.
    while first > 0 && width(first - 1..count) <= room {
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
    with(|state| {
        let (view, first, bar) = match state.focused.as_mut().filter(|focused| focused.key == key) {
            Some(focused) => {
                let line = &focused.line;
                focused.first =
                    scrolled(line.chars.len(), line.caret, focused.first, room, |range| guessed(&line.chars[range], secret));
                let selection = line.selection();
                // A selection that began before what is shown is shown from there.
                let from = selection.start.max(focused.first);
                let end = (selection.end + SHOWN_AFTER).min(line.chars.len());
                let view = View {
                    focused: true,
                    empty: line.chars.is_empty(),
                    before: shown(&line.chars[focused.first..from]),
                    selected: shown(&line.chars[from..selection.end]),
                    after: shown(&line.chars[selection.end..end]),
                };
                // The caret is drawn where nothing is selected.
                (view, focused.first, selection.is_empty().then(|| line.caret - focused.first))
            }
            None => {
                let chars: Vec<char> = state.texts.get(key).map(|text| text.chars().take(SHOWN_AFTER).collect()).unwrap_or_default();
                (View { focused: false, empty: chars.is_empty(), before: shown(&chars), ..View::default() }, 0, None)
            }
        };
        let drawn = Drawn { first, text: [view.before.as_str(), &view.selected, &view.after].concat(), bar };
        if state.drawn.get(key) != Some(&drawn) {
            state.drawn.insert(key.to_owned(), drawn);
        }
        view
    })
}

/// Where each character of `text` starts when Phoenix draws it on a line,
/// and where the last ends: measured in Phoenix's font, or guessed.
fn edges(text: &str) -> Vec<f32> {
    let count = text.chars().count();
    // Drawn with no-break spaces, as `gpui.rs` draws a field's text.
    crate::overlay::text_edges(&text.replace(' ', "\u{a0}")).filter(|edges| edges.len() == count + 1).unwrap_or_else(|| {
        std::iter::once(0.0)
            .chain(text.chars().scan(0.0, |at, character| {
                *at += advance(character);
                Some(*at)
            }))
            .collect()
    })
}

/// Which of the characters a text was drawn in a point is at: the place
/// between two of them nearest it, and the character it is on. `edges` is
/// where each starts at some size, `width` how wide the text was drawn,
/// its caret with it when there is one after `bar` characters, and `x` how
/// far the point is from where the text starts.
fn pointed(edges: &[f32], bar: Option<usize>, width: f32, x: f32) -> (usize, usize) {
    let count = edges.len().saturating_sub(1);
    let natural = edges.last().copied().unwrap_or(0.0);
    if count == 0 || natural <= 0.0 {
        return (0, 0);
    }
    let caret = if bar.is_some() { BAR } else { 0.0 };
    let scale = (width - caret).max(1.0) / natural;
    // The caret pushes what is after it along.
    let edge = |index: usize| edges[index] * scale + if bar.is_some_and(|bar| index > bar) { BAR } else { 0.0 };
    let nearest = (0..=count).min_by(|&a, &b| (edge(a) - x).abs().total_cmp(&(edge(b) - x).abs())).unwrap_or(0);
    let on = (0..count).rev().find(|&index| edge(index) <= x).unwrap_or(0);
    (nearest, on)
}

/// Where in `key`'s text the point `x` pixels across the window is: the
/// place between two characters nearest it, and the character it is on,
/// both counted in the whole text. `None` where the text's place is not
/// known. With `past`, a point before the first character drawn is at the
/// character before that one, so a drag past the field's edge brings the
/// text along.
fn pointed_in(state: &State, key: &str, x: f32, past: bool) -> Option<(usize, usize)> {
    let drawn = state.drawn.get(key)?;
    if drawn.text.is_empty() {
        return placed::available().then_some((drawn.first, drawn.first));
    }
    let place = placed::place(What::Text(key))?;
    if past && x < place.left - 1.0 && drawn.first > 0 {
        return Some((drawn.first - 1, drawn.first - 1));
    }
    let (nearest, on) = pointed(&edges(&drawn.text), drawn.bar, place.width, x - place.left);
    Some((drawn.first + nearest, drawn.first + on))
}

/// Focuses the field, leaving any other, with the caret at the end of its
/// text. Runs on Phoenix's UI thread.
pub(crate) fn focus(key: &str, kind: Kind) {
    focus_as(key, kind, false);
}

/// The field's click: Phoenix's button under it was pressed and let go.
/// A field the press already put the caret in keeps it; any other is
/// focused, with the caret where it was pressed, and what lies between
/// there and where the button was let go selected.
pub(crate) fn clicked(key: &str, kind: Kind) {
    let took = with(|state| std::mem::take(&mut state.took) && state.focused.as_ref().is_some_and(|focused| focused.key == key));
    if !took {
        focus_as(key, kind, true);
    }
}

fn focus_as(key: &str, kind: Kind, clicked: bool) {
    if !wire() {
        crate::log("settings", "WARN", "a text field cannot take the keyboard");
        return;
    }
    blur();
    let mut composes = false;
    with(|state| {
        let text = state.texts.get(key).cloned().unwrap_or_default();
        let mut focused = Focused::new(key, kind, &text);
        let end = focused.line.chars.len();
        let pressed = state.pressed.filter(|_| clicked);
        match pressed.and_then(|(x, _)| pointed_in(state, key, x, false)) {
            Some((nearest, _)) => {
                focused.line.anchor = nearest.min(end);
                focused.line.caret = match state.released.zip(pressed) {
                    Some(((to, _), (from, _))) if (to - from).abs() > NEAR => {
                        pointed_in(state, key, to, false).map_or(nearest, |(nearest, _)| nearest).min(end)
                    }
                    _ => focused.line.anchor,
                };
                // The first of a run of quick clicks.
                state.clicks = Presses::first(pressed);
                state.clicked = None;
            }
            // Its text cannot be placed: a second click selects all of it.
            None if clicked => {
                let again = state.clicked.take().is_some_and(|(clicked, at)| clicked == key && at.elapsed() < DOUBLE_CLICK);
                if again {
                    focused.line.select_all();
                } else {
                    state.clicked = Some((key.to_owned(), Instant::now()));
                }
            }
            None => {}
        }
        composes = !focused.kind.secret;
        state.focused = Some(focused);
        state.high = None;
    });
    input_method(composes);
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// The left button pressed at a point of the window. `true` when the
/// field that has the keyboard took it: it keeps the keyboard, with the
/// caret where the press was, or with Shift what lies between the two
/// selected; a second quick press there selects the word, a third all.
fn press(x: f32, y: f32, shift: bool) -> bool {
    let took = with(|state| {
        let key = state.focused.as_ref()?.key.clone();
        placed::place(What::Field(&key)).filter(|field| field.holds(x, y))?;
        let (nearest, on) = pointed_in(state, &key, x, false)?;
        let count = state.clicks.count(x, y);
        let focused = state.focused.as_mut()?;
        let line = &mut focused.line;
        match count {
            1 => {
                line.caret = nearest.min(line.chars.len());
                if !shift {
                    line.anchor = line.caret;
                }
            }
            // A secret has no words to tell apart.
            2 if !focused.kind.secret => {
                let word = word_at(&line.chars, on);
                (line.anchor, line.caret) = (word.start, word.end);
            }
            _ => line.select_all(),
        }
        focused.typing = false;
        state.took = true;
        state.dragging = count == 1;
        Some(())
    });
    if took.is_some() {
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
    took.is_some()
}

/// The mouse moved to `x` pixels across the window with the left button
/// still down from a press the focused field took: the selection reaches
/// from where it was pressed to there.
fn drag(x: f32) {
    let moved = with(|state| {
        if !state.dragging {
            return false;
        }
        let Some(key) = state.focused.as_ref().map(|focused| focused.key.clone()) else {
            state.dragging = false;
            return false;
        };
        let Some((nearest, _)) = pointed_in(state, &key, x, true) else { return false };
        let Some(focused) = state.focused.as_mut() else { return false };
        let to = nearest.min(focused.line.chars.len());
        let moved = focused.line.caret != to;
        focused.line.caret = to;
        focused.typing = false;
        moved
    });
    if moved {
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
}

/// Leaves the focused field, if one is, committing its text if it changed.
pub(crate) fn blur() {
    // What was typed in one of Discord's own fields is committed too.
    super::native::commit_typed();
    let left = with(|state| {
        state.took = false;
        state.dragging = false;
        let focused = state.focused.take()?;
        let text = focused.line.text();
        state.texts.insert(focused.key.clone(), text.clone());
        Some((focused.key, focused.kind.commit, focused.before, text))
    });
    let Some((key, commit, before, text)) = left else { return };
    input_method(false);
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

/// Where in the window the left button was last let go, in the pixels
/// pages are laid out in: where a click Phoenix has just told of landed.
pub(crate) fn released_at() -> Option<(f32, f32)> {
    with(|state| state.released)
}

/// The point of `window` a mouse message is about, in the pixels pages
/// are laid out in.
fn point(window: HWND, lparam: LPARAM) -> Option<(f32, f32)> {
    let (x, y) = (f32::from(lparam as i16), f32::from((lparam >> 16) as i16));
    // SAFETY: reads the scale of the window whose message this is.
    let dpi = unsafe { GetDpiForWindow(window) };
    (dpi != 0).then(|| (x * 96.0 / dpi as f32, y * 96.0 / dpi as f32))
}

/// Has `told` hear of the mouse moving in Phoenix's window, leaving it and
/// turning its wheel. `false` where the window cannot be listened to.
pub(crate) fn watch_mouse(told: fn(Mouse)) -> bool {
    if !wire() {
        return false;
    }
    let mut watching = MOUSE.lock().unwrap_or_else(PoisonError::into_inner);
    if !watching.iter().any(|&known| std::ptr::fn_addr_eq(known, told)) {
        watching.push(told);
    }
    true
}

/// Notes where in `window` the left button went down.
fn note_press(window: HWND, lparam: LPARAM) {
    let at = point(window, lparam);
    with(|state| {
        state.pressed = at;
        state.released = None;
        state.took = false;
        state.dragging = false;
    });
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

/// Has Phoenix's own controls on ProtonnCord's pages hear of what the user
/// does in the window. Called on Phoenix's UI thread.
pub(super) fn listen() {
    wire();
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
        // A key may change what one of Phoenix's own controls holds.
        if matches!(message.message, WM_KEYDOWN | WM_CHAR | WM_IME_COMPOSITION) {
            let _ = std::panic::catch_unwind(|| super::native::input(false));
        }
        // Tab takes the keyboard out of a dropdown, and Escape shuts it.
        if message.message == WM_KEYDOWN && matches!(message.wParam, VK_TAB | VK_ESCAPE) {
            let _ = std::panic::catch_unwind(super::native::left_by_key);
        }
        // Enter is the end of what was typed in a field.
        if message.message == WM_KEYDOWN && message.wParam == VK_RETURN {
            let _ = std::panic::catch_unwind(|| super::native::leave_fields(None));
        }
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

/// `ImmAssociateContextEx`'s flag for the thread's own input context.
const IACE_DEFAULT: u32 = 0x0010;

#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmAssociateContextEx(window: HWND, context: *mut core::ffi::c_void, flags: u32) -> i32;
    fn ImmGetContext(window: HWND) -> *mut core::ffi::c_void;
    fn ImmGetCompositionStringW(context: *mut core::ffi::c_void, index: u32, buffer: *mut core::ffi::c_void, bytes: u32) -> i32;
    fn ImmReleaseContext(window: HWND, context: *mut core::ffi::c_void) -> i32;
}

/// Gives Phoenix's window its input method, or takes it away as Phoenix
/// does while none of its text boxes has the keyboard. On the window's own
/// thread; from any other, Windows changes nothing.
fn input_method(on: bool) {
    let window = crate::window::handle();
    if window.is_null() {
        return;
    }
    // SAFETY: the window's association with its thread's own input context,
    // or with none.
    unsafe { ImmAssociateContextEx(window, std::ptr::null_mut(), if on { IACE_DEFAULT } else { 0 }) };
}

/// The text an input method has finished composing in `window`, in UTF-16;
/// empty where there is none.
fn composed(window: HWND) -> Vec<u16> {
    // SAFETY: the window's own input context, on its thread; the buffer is
    // as long as the length given with it, and the context is given back.
    unsafe {
        let context = ImmGetContext(window);
        if context.is_null() {
            return Vec::new();
        }
        // The length comes in bytes; an error is negative.
        let bytes = ImmGetCompositionStringW(context, GCS_RESULTSTR, std::ptr::null_mut(), 0);
        let mut units = vec![0u16; usize::try_from(bytes).unwrap_or(0) / 2];
        if !units.is_empty() {
            let copied = ImmGetCompositionStringW(context, GCS_RESULTSTR, units.as_mut_ptr().cast(), (units.len() * 2) as u32);
            units.truncate(usize::try_from(copied).unwrap_or(0) / 2);
        }
        ImmReleaseContext(window, context);
        units
    }
}

/// Whether `key` is held, on the thread whose messages these are; under
/// a test, as the test says.
fn held(key: usize) -> bool {
    crate::shortcuts::held(key as u16)
}

/// Tells whoever watches the mouse what a message says of it.
fn tell_mouse(window: HWND, message: u32, lparam: LPARAM) {
    let did = match message {
        WM_MOUSEMOVE => point(window, lparam).map(|(x, y)| Mouse::Moved(x, y)),
        WM_MOUSELEAVE => Some(Mouse::Left),
        WM_MOUSEWHEEL => Some(Mouse::Wheeled),
        _ => None,
    };
    let Some(did) = did else { return };
    let watching = MOUSE.lock().unwrap_or_else(PoisonError::into_inner).clone();
    for told in watching {
        let _ = std::panic::catch_unwind(|| told(did));
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A test has the host stand in for an input method.
    if crate::test_input::composes(message) {
        let _ = std::panic::catch_unwind(|| crate::test_input::compose(window, wparam, lparam));
        return 0;
    }
    if matches!(message, WM_XBUTTONDOWN | WM_XBUTTONUP) {
        let button = (wparam >> 16) & 0xffff;
        if matches!(button, 1 | 2) {
            if message == WM_XBUTTONDOWN {
                let handled = std::panic::catch_unwind(|| super::sidebar::navigate(button == 2)).unwrap_or(false);
                NAV_BUTTON.set(if handled { button } else { 0 });
                if handled { return 1; }
            } else if NAV_BUTTON.take() == button {
                return 1;
            }
        }
    }
    let pressed = matches!(message, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_NCLBUTTONDOWN);
    // So may the mouse: dragged, let go, or its wheel turned.
    match message {
        WM_LBUTTONDOWN => {
            let at = point(window, lparam);
            super::native::pressed(
                at.and_then(|(x, y)| placed::dropdown_at(x, y)),
                at.and_then(|(x, y)| placed::field_at(x, y)),
            );
        }
        WM_LBUTTONUP => super::native::let_go(),
        WM_MOUSEMOVE if wparam & MK_LBUTTON != 0 => super::native::input(false),
        WM_MOUSEMOVE => super::native::hovered(point(window, lparam).and_then(|(x, y)| placed::dropdown_at(x, y))),
        WM_MOUSELEAVE => super::native::mouse_over(None),
        // Another window has the keyboard: the user is in no dropdown, and
        // in no field.
        WM_KILLFOCUS => {
            super::native::shut();
            super::native::leave_fields(None);
            super::native::input(false);
        }
        WM_MOUSEWHEEL | WM_CHAR => super::native::input(false),
        _ => {}
    }
    match message {
        WM_LBUTTONDOWN => {
            note_press(window, lparam);
            if let Some((x, y)) = point(window, lparam) {
                let _ = std::panic::catch_unwind(|| super::slider::pressed(x, y));
                let _ = std::panic::catch_unwind(|| super::gpui::menu_pressed(x, y));
            }
        }
        WM_LBUTTONUP => {
            let at = point(window, lparam);
            with(|state| {
                state.released = at;
                state.dragging = false;
            });
            if let Some((x, _)) = at {
                let _ = std::panic::catch_unwind(|| super::slider::released(x));
            }
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_MOUSEWHEEL => {
            if let (WM_MOUSEMOVE, Some((x, _))) = (message, point(window, lparam)) {
                let _ = std::panic::catch_unwind(|| super::slider::moved(x, wparam & MK_LBUTTON != 0));
            }
            tell_mouse(window, message, lparam);
        }
        _ => {}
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
            // Phoenix would give the text to whatever of its own last
            // had the keyboard.
            WM_IME_COMPOSITION if lparam as u32 & GCS_RESULTSTR != 0 => {
                composed(window).into_iter().for_each(type_unit);
                true
            }
            WM_KILLFOCUS => {
                blur();
                false
            }
            // In the focused field it moves the caret; anywhere else the
            // field is left.
            WM_LBUTTONDOWN => {
                if !point(window, lparam).is_some_and(|(x, y)| press(x, y, held(VK_SHIFT))) {
                    blur();
                }
                false
            }
            _ if pressed => {
                blur();
                false
            }
            WM_MOUSEMOVE => {
                match point(window, lparam).filter(|_| wparam & MK_LBUTTON != 0) {
                    Some((x, _)) => drag(x),
                    // The button was let go where the window did not see.
                    None => with(|state| state.dragging = false),
                }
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
    if let (WM_LBUTTONUP, Some((x, y))) = (message, point(window, lparam)) {
        let _ = std::panic::catch_unwind(|| super::gpui::menu_released(x, y));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clipboard that holds what a test gave it.
    struct Kept(Option<String>, bool);

    impl Clipboard for Kept {
        fn text(&mut self) -> Option<String> {
            self.0.clone()
        }

        fn set(&mut self, text: &str) -> bool {
            if !self.1 {
                return false;
            }
            self.0 = Some(text.to_owned());
            true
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
        let mut clipboard = Kept(Some("  first line\r\nsecond\tline \n".to_owned()), true);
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
        // An unavailable clipboard must not replace the selection.
        let mut field = Focused::new("field", SEARCH, "kept");
        field.apply(&Edit::SelectAll, &mut Kept(None, true));
        field.apply(&Edit::Paste, &mut Kept(None, false));
        assert_eq!(marked(&field.line), "[kept]");
        field.apply(&Edit::Cut, &mut Kept(None, false));
        assert_eq!(marked(&field.line), "[kept]");
        // With nothing selected, the clipboard is left as it was.
        let mut field = Focused::new("field", SEARCH, "kept");
        let mut clipboard = Kept(Some("before".into()), true);
        field.apply(&Edit::Copy, &mut clipboard);
        field.apply(&Edit::Cut, &mut clipboard);
        assert_eq!((clipboard.0.as_deref(), marked(&field.line).as_str()), (Some("before"), "kept|"));
    }

    #[test]
    fn a_secret_is_never_copied() {
        let mut field = Focused::new("field", Kind { secret: true, ..SEARCH }, "key one");
        let mut clipboard = Kept(None, true);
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
        let done = search.apply(&Edit::Escape, &mut Kept(None, true));
        assert_eq!((marked(&search.line).as_str(), done.leave), ("|", false));
        assert!(search.apply(&Edit::Escape, &mut Kept(None, true)).leave);
        // Emptying it can be taken back.
        search.apply(&Edit::Undo, &mut Kept(None, true));
        assert_eq!(search.line.text(), "text");

        let mut field = Focused::new("field", value(), "kept");
        field.apply(&Edit::Insert('x'), &mut Kept(None, true));
        let done = field.apply(&Edit::Escape, &mut Kept(None, true));
        assert_eq!((field.line.text().as_str(), done.leave), ("kept", true));
        assert!(field.apply(&Edit::Leave, &mut Kept(None, true)).leave);
    }

    #[test]
    fn a_field_holds_at_most_its_length() {
        let mut field = Focused::new("field", SEARCH, &"x".repeat(MAX_LENGTH));
        let mut clipboard = Kept(Some("more".into()), true);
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
        let scrolled = |chars: &[char], caret: usize, first: usize, room: f32, secret: bool| {
            scrolled(chars.len(), caret, first, room, |range| guessed(&chars[range], secret))
        };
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

    #[test]
    fn a_double_click_takes_the_word_under_it() {
        let chars: Vec<char> = "copy that,  over".chars().collect();
        assert_eq!(word_at(&chars, 0), 0..4);
        assert_eq!(word_at(&chars, 3), 0..4);
        // The space between two words, the mark after one, a run of spaces.
        assert_eq!(word_at(&chars, 4), 4..5);
        assert_eq!(word_at(&chars, 9), 9..10);
        assert_eq!(word_at(&chars, 10), 10..12);
        // Past the end it is the last word.
        assert_eq!(word_at(&chars, 99), 12..16);
        assert_eq!(word_at(&[], 3), 0..0);
    }

    #[test]
    fn a_point_in_a_drawn_text_is_between_two_characters() {
        // Four characters, each ten wide as measured and drawn twice that.
        let edges = [0.0, 10.0, 20.0, 30.0, 40.0];
        assert_eq!(pointed(&edges, None, 80.0, -5.0), (0, 0));
        assert_eq!(pointed(&edges, None, 80.0, 9.0), (0, 0));
        assert_eq!(pointed(&edges, None, 80.0, 11.0), (1, 0));
        assert_eq!(pointed(&edges, None, 80.0, 29.0), (1, 1));
        assert_eq!(pointed(&edges, None, 80.0, 71.0), (4, 3));
        assert_eq!(pointed(&edges, None, 80.0, 500.0), (4, 3));
        // A caret after the second pushes the rest along by its width.
        assert_eq!(pointed(&edges, Some(2), 82.0, 41.0), (2, 2));
        assert_eq!(pointed(&edges, Some(2), 82.0, 52.0), (3, 2));
        assert_eq!(pointed(&edges, Some(2), 82.0, 81.0), (4, 3));
        // No text: the caret alone.
        assert_eq!(pointed(&[0.0], Some(0), BAR, 5.0), (0, 0));
    }

    #[test]
    fn what_a_field_draws_is_kept_for_placing_the_mouse_in_it() {
        const KEY: &str = "test-what-a-field-draws";
        set_text(KEY, "two words");
        let view = view(KEY, 300.0, false);
        assert_eq!(view.before, "two words");
        let drawn = with(|state| state.drawn.get(KEY).cloned());
        assert_eq!(drawn, Some(Drawn { first: 0, text: "two words".into(), bar: None }));
        // Measured or guessed, every character has its edges, left to right.
        let edges = edges("two words");
        assert_eq!(edges.len(), 10);
        assert!(edges.windows(2).all(|pair| pair[1] > pair[0]), "{edges:?}");
    }
    /// An entry with `text` in it, each character ten pixels wide.
    fn entry(text: &str, room: f32) -> Entry {
        let mut entry = Entry::new(|text| (0..=text.chars().count()).map(|at| at as f32 * 10.0).collect());
        entry.fit(room);
        assert!(text.is_empty() || entry.typed(text));
        entry
    }

    #[test]
    fn a_line_asked_for_is_typed_and_edited() {
        let mut line = entry("one two", 200.0);
        assert_eq!(line.seen(), Seen { text: "one two".into(), caret: 70.0, selected: None });
        let mut kept = Kept(None, true);
        // Keys that do not edit are the window's.
        for key in ["Enter", "Tab", "Escape", "Space", "K", "F1", "no such key"] {
            assert_eq!(line.key_with(key, false, false, &mut kept), None, "{key}");
        }
        assert_eq!(line.key_with("Left", true, true, &mut kept), Some(true));
        assert_eq!(line.seen().selected, Some((40.0, 70.0)));
        assert_eq!(line.key_with("X", true, false, &mut kept), Some(true));
        assert_eq!((line.text().as_str(), kept.0.as_deref()), ("one ", Some("two")));
        line.key_with("Home", false, false, &mut kept);
        line.key_with("V", true, false, &mut kept);
        assert_eq!((line.text().as_str(), line.seen().caret), ("twoone ", 30.0));
        line.key_with("Z", true, false, &mut kept);
        assert_eq!(line.text(), "one ");
        assert!(line.typed("\u{1f600}\u{8}"));
        assert_eq!(line.text(), "\u{1f600}one ");
    }

    #[test]
    fn the_mouse_works_in_a_line_asked_for() {
        let mut line = entry("one two three", 1000.0);
        line.press(34.0, 5.0, false);
        assert_eq!((line.seen().caret, line.seen().selected), (30.0, None));
        assert_eq!(line.drag(76.0), Some(true));
        assert_eq!(line.seen().selected, Some((30.0, 80.0)));
        line.release();
        assert_eq!(line.drag(90.0), None);
        // Again at once: the word, then all of it.
        line.press(45.0, 5.0, false);
        line.press(45.0, 5.0, false);
        assert_eq!(line.seen().selected, Some((40.0, 70.0)));
        line.press(45.0, 5.0, false);
        assert_eq!(line.seen().selected, Some((0.0, 130.0)));
        line.press(500.0, 5.0, false);
        assert_eq!(line.seen().caret, 130.0);
        line.press(2.0, 5.0, true);
        assert_eq!(line.seen().selected, Some((0.0, 130.0)));
    }

    #[test]
    fn a_line_asked_for_scrolls_with_its_caret() {
        let mut line = entry("0123456789", 45.0);
        // Four characters fit, and the last typed is among them.
        assert_eq!(line.seen(), Seen { text: "6789".into(), caret: 40.0, selected: None });
        line.press(5.1, 5.0, false);
        assert_eq!(line.drag(-20.0), Some(true));
        // What is selected goes on past what is shown.
        assert_eq!(line.seen(), Seen { text: "5678".into(), caret: 0.0, selected: Some((0.0, 20.0)) });
        line.fit(1000.0);
        assert_eq!(line.seen().text, "0123456789");
        assert_eq!(entry("", 45.0).seen(), Seen { text: String::new(), caret: 0.0, selected: None });
    }
}
