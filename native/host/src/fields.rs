//! `protoncord.composer`: the text field that has the keyboard in Phoenix's
//! window, for plugins that help the user type in it (code completion, an
//! editor's indentation).
//!
//! **Reading.** Phoenix draws with GPUI and describes its interface to
//! screen readers with AccessKit, through Windows UI Automation: a text
//! field is an Edit element with the Text pattern, which gives its text and
//! selection. A thread of the host's asks UI Automation, in Phoenix's own
//! process, for the focused element after each key or click Phoenix takes
//! (and twice a second while nothing happens), and tells plugins when what
//! it holds changed. Phoenix builds its accessibility tree only once it is
//! first asked, so nothing is asked while no plugin listens. The Text
//! pattern there neither moves the caret nor gives its place on screen, and
//! the Value pattern does not set the text: both were tried (December 2026).
//!
//! **Keys.** A plugin names keys it takes while a field has the keyboard.
//! The hook on Phoenix's UI thread (`shortcuts.rs`) gives a key press to
//! [`take`], which keeps it from Phoenix and has the reading thread tell
//! the plugin, with the field as it is once Phoenix has handled what came
//! before the key.
//!
//! **Edits.** Typing is the only way into the field, so an edit is made of
//! posted keys, the same messages a keyboard makes: the arrows to move the
//! caret, Shift with them to select, characters to type over the selection,
//! Backspace to remove it, and Shift+Enter for a new line (Enter alone sends
//! outside a code block). Phoenix reads the modifiers from its thread's key
//! state, so while the edit's keys are taken the hook sets that state as
//! each key needs it (Shift down to select, nothing else held), and puts
//! back what the user holds after the last one. Posted messages are taken
//! before any input from the keyboard, so nothing the user presses comes in
//! between. The caret moves a grapheme a press, so offsets are counted in
//! graphemes, near enough for what a chat message holds, and the field is
//! read again after the edit to check it ended as asked.

use crate::{log, overlay::Lane};
use protoncord_phoenix_api::{
    COMPOSER_CHANGED, COMPOSER_KEY, CONFLICT, DENIED, ERROR, INVALID_ARGUMENT, MAX_COMPOSER_KEYS, MAX_COMPOSER_TEXT,
    NOT_FOUND, OK, Status, UNSUPPORTED,
};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Condvar, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState},
        WindowsAndMessaging::{
            GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId, MSG, PostMessageW,
        },
    },
};

const WM_NULL: u32 = 0x0000;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_IME_ENDCOMPOSITION: u32 = 0x010e;

const VK_BACK: u16 = 0x08;
const VK_RETURN: u16 = 0x0d;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LEFT: u16 = 0x25;
const VK_RIGHT: u16 = 0x27;
const VK_LSHIFT: usize = 0xa0;
const VK_RSHIFT: usize = 0xa1;
const VK_LCONTROL: usize = 0xa2;
const VK_RCONTROL: usize = 0xa3;
const VK_LMENU: usize = 0xa4;
const VK_RMENU: usize = 0xa5;

/// The mark an edit's messages carry in bits 25 to 28 of their `lParam`,
/// which keyboard messages leave clear; the hook clears it before Phoenix
/// sees the message.
const MARK: isize = 0xd << 25;
const MARK_BITS: isize = 0xf << 25;
/// The `wParam` of the posted `WM_NULL` that ends an edit.
const END_OF_EDIT: usize = 0x5043_4544;

/// How long after a key or click the field is read, and again, while
/// Phoenix draws what it did.
const AFTER_INPUT: [Duration; 3] = [Duration::from_millis(20), Duration::from_millis(70), Duration::from_millis(180)];
/// How often the field is read while nothing happens.
const IDLE: Duration = Duration::from_millis(500);
/// How long an edit waits for Phoenix to take its keys, and for the field
/// to show it.
const EDIT_TAKEN: Duration = Duration::from_secs(2);
const EDIT_SHOWN: Duration = Duration::from_millis(800);

pub(crate) fn available() -> Result<(), String> {
    Ok(())
}

// ---------------------------------------------------------------------------
// What the field holds.

/// A text field that has the keyboard.
#[derive(Clone, Debug, PartialEq)]
struct Field {
    /// Its text, as UTF-16, as UI Automation counts it.
    text: Vec<u16>,
    start: usize,
    end: usize,
    /// Where it is, in Phoenix's window's logical pixels.
    place: Option<(f32, f32, f32, f32)>,
}

#[derive(Default)]
struct Seen {
    version: u64,
    field: Option<Field>,
}

static SEEN: Mutex<Seen> = Mutex::new(Seen { version: 0, field: None });
/// Whether a field had the keyboard when last read: the hook takes keys
/// only then.
static FOCUSED: AtomicBool = AtomicBool::new(false);

fn state_json(version: u64, field: Option<&Field>) -> String {
    let Some(field) = field else {
        return format!(r#"{{"version":{version},"focused":false}}"#);
    };
    let text = String::from_utf16_lossy(&field.text);
    let place = field.place.map_or_else(
        || "null".to_owned(),
        |(x, y, width, height)| format!(r#"{{"x":{x},"y":{y},"width":{width},"height":{height}}}"#),
    );
    format!(
        r#"{{"version":{version},"focused":true,"text":{},"start":{},"end":{},"box":{place}}}"#,
        serde_json::Value::String(text),
        field.start,
        field.end
    )
}

// ---------------------------------------------------------------------------
// Plugins: their handlers and keys.

/// Each plugin's handler.
static LANES: Mutex<Option<HashMap<u64, Lane>>> = Mutex::new(None);

/// A key a plugin takes: modifiers and the key's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    ctrl: bool,
    alt: bool,
    shift: bool,
    code: u16,
}

impl Key {
    fn parse(text: &str) -> Result<Self, &'static str> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let name = parts.pop().filter(|name| !name.is_empty()).ok_or("a key is named last")?;
        let code = crate::shortcuts::key_code(name).ok_or("not a key the host knows")?;
        let mut key = Self { ctrl: false, alt: false, shift: false, code };
        for part in parts {
            let held = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => &mut key.ctrl,
                "alt" => &mut key.alt,
                "shift" => &mut key.shift,
                _ => return Err("a modifier is not Ctrl, Alt or Shift"),
            };
            if *held {
                return Err("a modifier is named twice");
            }
            *held = true;
        }
        Ok(key)
    }

    fn name(&self) -> String {
        let mut name = String::new();
        for (held, word) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if held {
                name.push_str(word);
            }
        }
        name.push_str(crate::shortcuts::key_name(self.code).unwrap_or("?"));
        name
    }

    /// Keys Windows or text editing need, which no plugin takes.
    fn reserved(&self) -> bool {
        let name = crate::shortcuts::key_name(self.code).unwrap_or("");
        (self.ctrl && !self.alt && matches!(name, "A" | "C" | "V" | "X" | "Z" | "Y" | "R"))
            || (self.alt && !self.ctrl && matches!(name, "F4" | "Tab" | "Space" | "Escape"))
            || (self.ctrl && self.alt && name == "Delete")
    }
}

/// The keys plugins take, each with its owner and the name it gave.
static KEYS: RwLock<Vec<(u64, Key, String)>> = RwLock::new(Vec::new());

fn parse_keys(json: &str) -> Result<Vec<(Key, String)>, String> {
    let value: Value = serde_json::from_str(json).map_err(|_| "the keys are not JSON".to_owned())?;
    let list = value.as_array().ok_or("the keys are not a list")?;
    if list.len() > MAX_COMPOSER_KEYS {
        return Err(format!("a plugin takes at most {MAX_COMPOSER_KEYS} keys"));
    }
    let mut keys: Vec<(Key, String)> = Vec::new();
    for item in list {
        let text = item.as_str().ok_or("a key is not text")?;
        let key = Key::parse(text).map_err(|why| format!("{text}: {why}"))?;
        if key.reserved() {
            return Err(format!("{} is kept for Windows and text editing", key.name()));
        }
        if keys.iter().any(|(other, _)| *other == key) {
            return Err(format!("{text} is listed twice"));
        }
        keys.push((key, text.to_owned()));
    }
    Ok(keys)
}

/// Replaces the keys the plugin `owner` takes.
pub(crate) fn set_keys(owner: u64, plugin: &str, json: &str) -> Status {
    let keys = match parse_keys(json) {
        Ok(keys) => keys,
        Err(why) => {
            log("composer", "WARN", &format!("{plugin}'s keys were not taken: {why}"));
            return INVALID_ARGUMENT;
        }
    };
    {
        let mut held = KEYS.write().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, key, _)) = held.iter().find(|(other, key, _)| *other != owner && keys.iter().any(|(wanted, _)| wanted == key)) {
            log("composer", "WARN", &format!("{} is another plugin's; {plugin}'s keys were not taken", key.name()));
            return CONFLICT;
        }
        held.retain(|(other, _, _)| *other != owner);
        held.extend(keys.into_iter().map(|(key, name)| (owner, key, name)));
    }
    activate();
    OK
}

/// Notes whether any plugin listens, and starts the hook and the reading
/// thread when one does.
fn activate() {
    let listening = listening();
    ACTIVE.store(listening, Ordering::Release);
    if listening {
        crate::shortcuts::watch();
        wake(None);
    } else {
        FOCUSED.store(false, Ordering::Release);
    }
}

pub(crate) fn set_handler(owner: u64, handler: Option<crate::overlay::Handler>) {
    let lane = handler.and_then(|handler| Lane::new(handler, "protoncord-composer-events"));
    let had = {
        let mut lanes = LANES.lock().unwrap_or_else(PoisonError::into_inner);
        let lanes = lanes.get_or_insert_with(HashMap::new);
        match lane {
            Some(lane) => lanes.insert(owner, lane),
            None => lanes.remove(&owner),
        }
    };
    drop(had);
    activate();
}

pub(crate) fn revoke(owner: u64) {
    KEYS.write().unwrap_or_else(PoisonError::into_inner).retain(|(other, _, _)| *other != owner);
    let lane = LANES.lock().unwrap_or_else(PoisonError::into_inner).as_mut().and_then(|lanes| lanes.remove(&owner));
    drop(lane);
    activate();
}

fn listening() -> bool {
    LANES.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|lanes| !lanes.is_empty())
        || !KEYS.read().unwrap_or_else(PoisonError::into_inner).is_empty()
}

fn tell_all(kind: u32, json: &str) {
    if let Some(lanes) = LANES.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        for lane in lanes.values() {
            lane.tell(kind, "", json.to_owned());
        }
    }
}

fn tell(owner: u64, kind: u32, key: &str, json: String) {
    if let Some(lane) = LANES.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|lanes| lanes.get(&owner)) {
        lane.tell(kind, key, json);
    }
}

// ---------------------------------------------------------------------------
// The hook on Phoenix's UI thread.

/// Whether a plugin listens: the hook does nothing for text fields until one
/// does.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// What the hook does with one of an edit's own messages: clears its mark
/// and sets the key state it needs, or ends the edit. `Some(taken)` for
/// those, `None` for every other message.
pub(crate) fn edit_message(message: &mut MSG) -> Option<bool> {
    if message.message == WM_NULL && message.wParam == END_OF_EDIT && message.lParam == MARK {
        end_of_edit();
        return Some(true);
    }
    if matches!(message.message, WM_KEYDOWN | WM_KEYUP | WM_CHAR) && message.lParam & MARK_BITS == MARK {
        message.lParam &= !MARK_BITS;
        if message.message == WM_KEYDOWN {
            edit_key_state();
        }
        return Some(false);
    }
    None
}

/// What the hook does with a message Phoenix takes: whether it was one of a
/// plugin's keys, which Phoenix is then not given. Also notes keys and
/// clicks, after which the field is read again.
pub(crate) fn take(message: &MSG) -> bool {
    if !ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    match message.message {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            wake(Some(AFTER_INPUT[0]));
            if !FOCUSED.load(Ordering::Acquire) {
                return false;
            }
            let held = crate::shortcuts::held;
            // AltGr types; it is never one of a plugin's keys. Repeats of a
            // held key are taken as presses, as an editor takes them.
            if held(0xa5) {
                return false;
            }
            let alt = (message.message == WM_SYSKEYDOWN && message.lParam & (1 << 29) != 0) || held(VK_MENU);
            let pressed = Key { ctrl: held(VK_CONTROL), alt, shift: held(VK_SHIFT), code: message.wParam as u16 };
            let found = KEYS
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|(_, key, _)| *key == pressed)
                .map(|(owner, _, name)| (*owner, name.clone()));
            let Some((owner, name)) = found else { return false };
            PRESSED.lock().unwrap_or_else(PoisonError::into_inner).push_back((owner, name));
            wake(Some(Duration::ZERO));
            true
        }
        WM_CHAR | WM_KEYUP | WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_IME_ENDCOMPOSITION => {
            wake(Some(AFTER_INPUT[0]));
            false
        }
        _ => false,
    }
}

/// Keys pressed that plugins took, in order, to tell them of.
static PRESSED: Mutex<VecDeque<(u64, String)>> = Mutex::new(VecDeque::new());

// ---------------------------------------------------------------------------
// The reading thread.

struct Wake {
    /// When to read next.
    due: Option<Instant>,
    /// Reads still to come after input.
    after: Vec<Instant>,
    edits: VecDeque<(String, SyncSender<Status>)>,
    /// When Phoenix last took a key or click.
    input: Option<Instant>,
}

static WAKE: Mutex<Wake> = Mutex::new(Wake { due: None, after: Vec::new(), edits: VecDeque::new(), input: None });

/// How long after Phoenix takes a key or click its window may be searched
/// for the focused field.
const SEARCH_AFTER_INPUT: Duration = Duration::from_secs(1);
static WOKEN: Condvar = Condvar::new();
static STARTED: OnceLock<()> = OnceLock::new();

/// Has the field read `after` from now, and a little later again; `None`
/// reads soon. Starts the thread the first time.
fn wake(after: Option<Duration>) {
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("protoncord-text-fields".into()).spawn(watch);
    });
    let now = Instant::now();
    let mut wake = WAKE.lock().unwrap_or_else(PoisonError::into_inner);
    let first = now + after.unwrap_or(AFTER_INPUT[0]);
    wake.due = Some(wake.due.map_or(first, |due| due.min(first)));
    if after.is_some_and(|after| !after.is_zero()) {
        wake.after = AFTER_INPUT[1..].iter().map(|later| now + *later).collect();
    }
    if after.is_some() {
        wake.input = Some(now);
    }
    WOKEN.notify_all();
}

fn watch() {
    let reader = match Reader::new() {
        Ok(reader) => reader,
        Err(error) => {
            log("composer", "WARN", &format!("text fields cannot be read: {error}"));
            return;
        }
    };
    log("composer", "INFO", "text fields are read for plugins");
    // Why no field was found, logged each time it changes.
    let mut why = "";
    loop {
        let (edit, input) = {
            let mut wake = WAKE.lock().unwrap_or_else(PoisonError::into_inner);
            let edit = loop {
                if let Some(edit) = wake.edits.pop_front() {
                    break Some(edit);
                }
                if !PRESSED.lock().unwrap_or_else(PoisonError::into_inner).is_empty() {
                    break None;
                }
                let now = Instant::now();
                let next = wake.due.into_iter().chain(wake.after.iter().copied()).min();
                match next {
                    Some(at) if at <= now => {
                        wake.due = None;
                        wake.after.retain(|later| *later > now);
                        break None;
                    }
                    Some(at) => wake = WOKEN.wait_timeout(wake, at - now).unwrap_or_else(PoisonError::into_inner).0,
                    None => {
                        let (woken, timed_out) =
                            WOKEN.wait_timeout(wake, IDLE).unwrap_or_else(PoisonError::into_inner);
                        wake = woken;
                        if timed_out.timed_out() && listening() {
                            break None;
                        }
                    }
                }
            };
            (edit, wake.input)
        };
        if !listening() {
            FOCUSED.store(false, Ordering::Release);
            if let Some((_, reply)) = edit {
                let _ = reply.send(NOT_FOUND);
            }
            continue;
        }
        let searched = edit.is_some() || input.is_some_and(|input| input.elapsed() < SEARCH_AFTER_INPUT);
        // A key a plugin took, or an edit, is acted on with everything typed
        // before it: Phoenix shows what was typed with its next frame.
        let waited = edit.is_some() || !PRESSED.lock().unwrap_or_else(PoisonError::into_inner).is_empty();
        let read = if waited { reader.read_settled(searched) } else { reader.read(searched) };
        let now = read.as_ref().err().copied().unwrap_or("");
        if now != why {
            why = now;
            let told = if now.is_empty() { "a text field has the keyboard".to_owned() } else { format!("no text field: {now}") };
            log("composer", "DEBUG", &told);
        }
        let field = read.ok();
        let (version, json) = note(field.clone());
        // Keys are told with the field as Phoenix left it before them.
        let pressed: Vec<(u64, String)> = PRESSED.lock().unwrap_or_else(PoisonError::into_inner).drain(..).collect();
        for (owner, name) in pressed {
            tell(owner, COMPOSER_KEY, &name, json.clone());
        }
        if let Some((request, reply)) = edit {
            let status = run_edit(&reader, &request, version, field);
            let _ = reply.send(status);
        }
    }
}

/// Keeps what was read, and tells the plugins when it changed. The version
/// and state the plugins have now.
fn note(field: Option<Field>) -> (u64, String) {
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    FOCUSED.store(field.is_some(), Ordering::Release);
    if seen.field != field {
        seen.version += 1;
        seen.field = field;
        let json = state_json(seen.version, seen.field.as_ref());
        drop(seen);
        tell_all(COMPOSER_CHANGED, &json);
        let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        return (seen.version, state_json(seen.version, seen.field.as_ref()));
    }
    (seen.version, state_json(seen.version, seen.field.as_ref()))
}

/// The state plugins were last told.
pub(crate) fn state() -> String {
    let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    state_json(seen.version, seen.field.as_ref())
}

// ---------------------------------------------------------------------------
// UI Automation.

struct Reader {
    automation: windows::Win32::UI::Accessibility::IUIAutomation,
    /// The text field found last, asked first whether it still has the
    /// keyboard.
    last: std::cell::RefCell<Option<windows::Win32::UI::Accessibility::IUIAutomationElement>>,
}

impl Reader {
    fn new() -> Result<Self, String> {
        use windows::Win32::{
            System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            UI::Accessibility::CUIAutomation,
        };
        // SAFETY: this thread joins the multithreaded apartment for good,
        // and makes the one automation object it uses.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let automation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|error| error.to_string())?;
            Ok(Self { automation, last: std::cell::RefCell::new(None) })
        }
    }

    /// The element of Phoenix's that has the keyboard. Windows' focus is
    /// the input desktop's, so when that is not Phoenix's, Phoenix's own
    /// window is searched for the element it says has the keyboard, but only
    /// just after Phoenix took a key or click (`searched`): Phoenix is used
    /// on another desktop then, as tests run it, or Windows has not caught
    /// up with it.
    fn focused(&self, searched: bool) -> Result<windows::Win32::UI::Accessibility::IUIAutomationElement, &'static str> {
        use windows::Win32::{
            Foundation::HWND,
            System::Variant::VARIANT,
            UI::Accessibility::{TreeScope_Descendants, UIA_ControlTypePropertyId, UIA_EditControlTypeId, UIA_HasKeyboardFocusPropertyId},
        };
        // SAFETY: COM calls on this thread's objects; every interface is
        // released when dropped.
        unsafe {
            let last = self.last.borrow().clone();
            if let Some(last) = last
                && last.CurrentHasKeyboardFocus().is_ok_and(|focused| focused.as_bool())
            {
                return Ok(last);
            }
            let system = self.automation.GetFocusedElement();
            if let Ok(element) = &system
                && element.CurrentProcessId().is_ok_and(|process| process as u32 == std::process::id())
            {
                return Ok(element.clone());
            }
            let window = crate::window::handle();
            if !searched || window.is_null() {
                return Err(if system.is_ok() { "another program has the keyboard" } else { "nothing has the keyboard" });
            }
            let root = self.automation.ElementFromHandle(HWND(window)).map_err(|_| "Phoenix's window has no element")?;
            let condition = self
                .automation
                .CreateAndCondition(
                    &self
                        .automation
                        .CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &VARIANT::from(true))
                        .map_err(|_| "a condition could not be made")?,
                    &self
                        .automation
                        .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_EditControlTypeId.0))
                        .map_err(|_| "a condition could not be made")?,
                )
                .map_err(|_| "a condition could not be made")?;
            root.FindFirst(TreeScope_Descendants, &condition).map_err(|_| "no text field of Phoenix's has the keyboard")
        }
    }

    /// The field once Phoenix has drawn what was typed into it: read until
    /// two reads a frame and more apart agree, for a little while.
    fn read_settled(&self, searched: bool) -> Result<Field, &'static str> {
        const APART: Duration = Duration::from_millis(25);
        let mut last = self.read(searched);
        for _ in 0..6 {
            std::thread::sleep(APART);
            let now = self.read(searched);
            if now == last {
                return now;
            }
            last = now;
        }
        last
    }

    /// The text field of Phoenix's that has the keyboard, if one does,
    /// outside conversations Secure Messaging protects; or why there is none.
    fn read(&self, searched: bool) -> Result<Field, &'static str> {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationTextPattern, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
            UIA_EditControlTypeId, UIA_TextPatternId,
        };
        if let Ok(channel) = crate::navigation::current()
            && crate::policy::channel_protected(channel)
        {
            return Err("the conversation is protected");
        }
        // SAFETY: COM calls on this thread's objects; every interface is
        // released when dropped.
        unsafe {
            let element = self.focused(searched)?;
            if element.CurrentControlType().map_err(|_| "the focus has no type")? != UIA_EditControlTypeId {
                return Err("what has the keyboard is not a text field");
            }
            let pattern = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .map_err(|_| "the text field has no text pattern")?;
            let document = pattern.DocumentRange().map_err(|_| "the text field's text cannot be read")?;
            let text = document.GetText((MAX_COMPOSER_TEXT + 1) as i32).map_err(|_| "the text field's text cannot be read")?;
            if text.len() > MAX_COMPOSER_TEXT {
                return Err("the text field holds too much");
            }
            let text: Vec<u16> = text.to_string().encode_utf16().collect();
            let (mut start, mut end) = (text.len(), text.len());
            if let Ok(selections) = pattern.GetSelection()
                && selections.Length().unwrap_or(0) > 0
                && let Ok(selection) = selections.GetElement(0)
            {
                let before = |endpoint| -> Option<usize> {
                    let range = document.Clone().ok()?;
                    range.MoveEndpointByRange(TextPatternRangeEndpoint_End, &selection, endpoint).ok()?;
                    Some(range.GetText(-1).ok()?.len())
                };
                start = before(TextPatternRangeEndpoint_Start).ok_or("the selection cannot be read")?.min(text.len());
                end = before(TextPatternRangeEndpoint_End).ok_or("the selection cannot be read")?.min(text.len()).max(start);
            }
            let place = element.CurrentBoundingRectangle().ok().and_then(|rect| logical_box(rect.left, rect.top, rect.right, rect.bottom));
            *self.last.borrow_mut() = Some(element);
            Ok(Field { text, start, end, place })
        }
    }
}

/// A rectangle on screen in Phoenix's window's logical pixels.
fn logical_box(left: i32, top: i32, right: i32, bottom: i32) -> Option<(f32, f32, f32, f32)> {
    let window = crate::window::handle();
    if window.is_null() || right <= left || bottom <= top {
        return None;
    }
    let mut corner = POINT { x: left, y: top };
    // SAFETY: plain queries of a live window; the point is a local.
    let (converted, dpi) = unsafe { (ScreenToClient(window, &mut corner), GetDpiForWindow(window)) };
    if converted == 0 {
        return None;
    }
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    let round = |value: f32| (value * 10.0).round() / 10.0;
    Some((
        round(corner.x as f32 / scale),
        round(corner.y as f32 / scale),
        round((right - left) as f32 / scale),
        round((bottom - top) as f32 / scale),
    ))
}

// ---------------------------------------------------------------------------
// Edits.

/// One key of an edit, as posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stroke {
    /// A key, with Shift held or not.
    Key { code: u16, shift: bool },
    /// A character, typed.
    Char(u16),
}

/// What the edit's keys need held, in order; the hook takes one for each
/// key it sees go down.
static HOLDS: Mutex<VecDeque<bool>> = Mutex::new(VecDeque::new());
/// The user's key state from before the edit, put back after it.
static SAVED: Mutex<Option<[u8; 256]>> = Mutex::new(None);
/// Set by the hook once the edit's last message was taken.
static ENDED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Sets the thread's key state for an edit's key: Shift as it needs, and
/// no Ctrl or Alt. The first saves the user's.
fn edit_key_state() {
    let shift = HOLDS.lock().unwrap_or_else(PoisonError::into_inner).pop_front().unwrap_or(false);
    let mut keys = [0u8; 256];
    // SAFETY: this thread's own key state, read and written whole.
    unsafe {
        if GetKeyboardState(keys.as_mut_ptr()) == 0 {
            return;
        }
        let mut saved = SAVED.lock().unwrap_or_else(PoisonError::into_inner);
        if saved.is_none() {
            *saved = Some(keys);
        }
        for key in [usize::from(VK_CONTROL), VK_LCONTROL, VK_RCONTROL, usize::from(VK_MENU), VK_LMENU, VK_RMENU, VK_RSHIFT] {
            keys[key] = 0;
        }
        let down = if shift { 0x80 } else { 0 };
        keys[usize::from(VK_SHIFT)] = down;
        keys[VK_LSHIFT] = down;
        SetKeyboardState(keys.as_ptr());
    }
}

/// Whether an edit's keys are being taken: the thread's key state is what
/// `edit_key_state` set, for no one's keyboard.
pub(crate) fn holds_keys() -> bool {
    SAVED.lock().unwrap_or_else(PoisonError::into_inner).is_some()
}

fn end_of_edit() {
    if let Some(keys) = SAVED.lock().unwrap_or_else(PoisonError::into_inner).take() {
        // SAFETY: as in `edit_key_state`.
        unsafe { SetKeyboardState(keys.as_ptr()) };
    }
    HOLDS.lock().unwrap_or_else(PoisonError::into_inner).clear();
    let (ended, signal) = &ENDED;
    *ended.lock().unwrap_or_else(PoisonError::into_inner) = true;
    signal.notify_all();
}

/// Where a key's caret stops are: the start of each grapheme, near enough
/// for chat (combining marks, joiners, variation selectors, skin tones and
/// flag pairs stay with what they follow).
fn caret_stops(text: &[u16]) -> Vec<usize> {
    let mut stops = vec![0];
    let mut at = 0;
    let mut previous: Option<char> = None;
    let mut flags = 0usize;
    for decoded in char::decode_utf16(text.iter().copied()) {
        let c = decoded.unwrap_or('\u{fffd}');
        let width = c.len_utf16();
        let joins = matches!(c as u32,
            0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe20..=0xfe2f
            | 0xfe00..=0xfe0f | 0xe0100..=0xe01ef | 0x1f3fb..=0x1f3ff | 0x200d)
            || previous == Some('\u{200d}')
            || (previous == Some('\r') && c == '\n');
        let flag = (0x1f1e6..=0x1f1ff).contains(&(c as u32));
        let joins = joins || (flag && flags % 2 == 1);
        flags = if flag { flags + 1 } else { 0 };
        if at > 0 && joins {
            stops.pop();
        }
        at += width;
        stops.push(at);
        previous = Some(c);
    }
    stops
}

/// How many caret moves there are between two offsets of `text`.
fn moves(stops: &[usize], from: usize, to: usize) -> usize {
    let (low, high) = (from.min(to), from.max(to));
    stops.iter().filter(|stop| **stop > low && **stop <= high).count()
}

/// The keys that make an edit: the field holds `text` with `start..end`
/// selected; `from..to` is replaced with `typed`, and the caret ends at
/// `caret`. Selections are made from the caret leftwards, so the caret is
/// first put at `to`.
fn strokes(text: &[u16], selection: (usize, usize), (from, to): (usize, usize), typed: &str, caret: usize, select: usize) -> Vec<Stroke> {
    let stops = caret_stops(text);
    let mut out = Vec::new();
    let (start, end) = selection;
    let replaces_selection = start != end && (from, to) == (start, end);
    if !replaces_selection {
        let mut at = end;
        if start != end {
            // An arrow with a selection only collapses it, to its end.
            out.push(Stroke::Key { code: VK_RIGHT, shift: false });
        }
        if to >= at {
            out.extend(std::iter::repeat_n(Stroke::Key { code: VK_RIGHT, shift: false }, moves(&stops, at, to)));
        } else {
            out.extend(std::iter::repeat_n(Stroke::Key { code: VK_LEFT, shift: false }, moves(&stops, to, at)));
        }
        at = to;
        out.extend(std::iter::repeat_n(Stroke::Key { code: VK_LEFT, shift: true }, moves(&stops, from, at)));
    }
    if typed.is_empty() {
        if from != to {
            out.push(Stroke::Key { code: VK_BACK, shift: false });
        }
    } else {
        for c in typed.chars() {
            if c == '\n' {
                out.push(Stroke::Key { code: VK_RETURN, shift: true });
            } else {
                let mut units = [0u16; 2];
                out.extend(c.encode_utf16(&mut units).iter().map(|unit| Stroke::Char(*unit)));
            }
        }
    }
    let mut after: Vec<u16> = text[..from].to_vec();
    after.extend(typed.encode_utf16());
    let landed = after.len();
    after.extend_from_slice(&text[to..]);
    let stops = caret_stops(&after);
    if caret >= landed {
        out.extend(std::iter::repeat_n(Stroke::Key { code: VK_RIGHT, shift: false }, moves(&stops, landed, caret)));
    } else {
        out.extend(std::iter::repeat_n(Stroke::Key { code: VK_LEFT, shift: false }, moves(&stops, caret, landed)));
    }
    // What is left selected after the caret, such as an argument to type
    // over.
    out.extend(std::iter::repeat_n(Stroke::Key { code: VK_RIGHT, shift: true }, moves(&stops, caret, caret + select)));
    out
}

/// The scan code and extended flag of a key an edit presses.
fn scan(code: u16) -> isize {
    match code {
        VK_BACK => 0x0e << 16,
        VK_RETURN => 0x1c << 16,
        VK_LEFT => (0x4b << 16) | (1 << 24),
        VK_RIGHT => (0x4d << 16) | (1 << 24),
        0x09 => 0x0f << 16,
        0x1b => 0x01 << 16,
        0x20 => 0x39 << 16,
        0x26 => (0x48 << 16) | (1 << 24),
        0x28 => (0x50 << 16) | (1 << 24),
        0x24 => (0x47 << 16) | (1 << 24),
        0x23 => (0x4f << 16) | (1 << 24),
        0x2e => (0x53 << 16) | (1 << 24),
        _ => {
            // SAFETY: a lookup in the keyboard layout.
            let scan = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW(u32::from(code), 0) };
            (scan as isize) << 16
        }
    }
}

/// Posts `strokes` to the window that has the keyboard, each held as it
/// says, and waits until Phoenix has taken the last.
fn post(strokes: &[Stroke], holds_for_key: impl Fn(&Stroke) -> bool) -> bool {
    let main = crate::window::handle();
    if main.is_null() {
        return false;
    }
    // SAFETY: queries about Phoenix's own UI thread and windows.
    let target = unsafe {
        let thread = GetWindowThreadProcessId(main, std::ptr::null_mut());
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(thread, &mut info) != 0 && !info.hwndFocus.is_null() { info.hwndFocus } else { main }
    };
    {
        let mut holds = HOLDS.lock().unwrap_or_else(PoisonError::into_inner);
        holds.clear();
        holds.extend(strokes.iter().filter(|stroke| matches!(stroke, Stroke::Key { .. })).map(&holds_for_key));
    }
    *ENDED.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
    let send = |message: u32, wparam: usize, lparam: isize| -> bool {
        // SAFETY: a message posted to one of Phoenix's windows.
        unsafe { PostMessageW(target as HWND, message, wparam as WPARAM, lparam as LPARAM) != 0 }
    };
    let mut posted = true;
    for stroke in strokes {
        posted &= match *stroke {
            Stroke::Key { code, .. } => {
                let lparam = 1 | scan(code) | MARK;
                send(WM_KEYDOWN, usize::from(code), lparam) && send(WM_KEYUP, usize::from(code), lparam | (1 << 30) | (1 << 31))
            }
            Stroke::Char(unit) => send(WM_CHAR, usize::from(unit), 1 | MARK),
        };
    }
    posted &= send(WM_NULL, END_OF_EDIT, MARK);
    if !posted {
        log("composer", "WARN", "an edit's keys could not all be posted");
    }
    let (ended, signal) = &ENDED;
    let ended = ended.lock().unwrap_or_else(PoisonError::into_inner);
    let (ended, _) = signal.wait_timeout_while(ended, EDIT_TAKEN, |ended| !*ended).unwrap_or_else(PoisonError::into_inner);
    *ended
}

/// Reads the field until `done` says it shows the edit, for a while.
fn settle(reader: &Reader, done: impl Fn(&Field) -> bool) -> Option<Field> {
    let started = Instant::now();
    let mut last = None;
    while started.elapsed() < EDIT_SHOWN {
        std::thread::sleep(Duration::from_millis(15));
        last = reader.read(true).ok();
        if last.as_ref().is_some_and(&done) {
            break;
        }
    }
    last
}

/// An edit a plugin asked for.
#[derive(Debug, PartialEq)]
enum Asked {
    Replace { version: u64, from: usize, to: usize, text: String, caret: usize, select: usize },
    Press { version: u64, key: Key },
}

fn parse_edit(json: &str) -> Result<Asked, &'static str> {
    let value: Value = serde_json::from_str(json).map_err(|_| "not JSON")?;
    let object = value.as_object().ok_or("not an object")?;
    let number = |key: &str| object.get(key).and_then(Value::as_u64).ok_or("a number is missing");
    let version = number("version")?;
    if let Some(press) = object.get("press") {
        if object.len() != 2 {
            return Err("a press has only a version and a key");
        }
        let key = Key::parse(press.as_str().ok_or("the key is not text")?)?;
        return Ok(Asked::Press { version, key });
    }
    if let Some(key) = object.keys().find(|key| !matches!(key.as_str(), "version" | "start" | "end" | "text" | "caret" | "select")) {
        let _ = key;
        return Err("the edit has something the host does not know");
    }
    let text = object.get("text").and_then(Value::as_str).ok_or("the text is missing")?;
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err("only new lines may be typed of the control characters");
    }
    let (from, to, caret) = (number("start")? as usize, number("end")? as usize, number("caret")? as usize);
    if from > to {
        return Err("the start is after the end");
    }
    let select = match object.get("select") {
        Some(select) => select.as_u64().ok_or("the selection is not a number")? as usize,
        None => 0,
    };
    Ok(Asked::Replace { version, from, to, text: text.to_owned(), caret, select })
}

/// Makes an edit the plugin asked for, on the reading thread, with the
/// field as it was just read. The plugin's few seconds were checked.
fn run_edit(reader: &Reader, request: &str, version: u64, field: Option<Field>) -> Status {
    let asked = match parse_edit(request) {
        Ok(asked) => asked,
        Err(why) => {
            log("composer", "WARN", &format!("an edit was refused: {why}"));
            return INVALID_ARGUMENT;
        }
    };
    let Some(field) = field else { return NOT_FOUND };
    match asked {
        Asked::Press { version: asked, key } => {
            if asked != version {
                return CONFLICT;
            }
            // The key goes to Phoenix as the plugin names it, without the
            // modifiers it names besides Shift.
            let stroke = Stroke::Key { code: key.code, shift: key.shift };
            if key.ctrl || key.alt {
                return INVALID_ARGUMENT;
            }
            if post(&[stroke], |stroke| matches!(stroke, Stroke::Key { shift: true, .. })) { OK } else { ERROR }
        }
        Asked::Replace { version: asked, from, to, text, caret, select } => {
            if asked != version {
                return CONFLICT;
            }
            if to > field.text.len() {
                return INVALID_ARGUMENT;
            }
            let mut expected: Vec<u16> = field.text[..from].to_vec();
            expected.extend(text.encode_utf16());
            expected.extend_from_slice(&field.text[to..]);
            let selected = caret.saturating_add(select);
            if selected > expected.len() {
                return INVALID_ARGUMENT;
            }
            let keys = strokes(&field.text, (field.start, field.end), (from, to), &text, caret, select);
            if keys.len() > 8192 {
                return INVALID_ARGUMENT;
            }
            if !post(&keys, |stroke| matches!(stroke, Stroke::Key { shift: true, .. })) {
                return ERROR;
            }
            let shown = settle(reader, |now| now.text == expected && now.start == caret && now.end == selected);
            match shown {
                Some(now) if now.text == expected && now.start == caret && now.end == selected => {
                    note(Some(now));
                    OK
                }
                Some(now) if now.text == expected && now.start == now.end => {
                    // The text is right and the caret is off: move it once,
                    // and select again.
                    let stops = caret_stops(&now.text);
                    let code = if caret > now.start { VK_RIGHT } else { VK_LEFT };
                    let (low, high) = (now.start.min(caret), now.start.max(caret));
                    let mut fix = vec![Stroke::Key { code, shift: false }; moves(&stops, low, high)];
                    fix.extend(std::iter::repeat_n(Stroke::Key { code: VK_RIGHT, shift: true }, moves(&stops, caret, selected)));
                    post(&fix, |stroke| matches!(stroke, Stroke::Key { shift: true, .. }));
                    let now = settle(reader, |now| now.start == caret && now.end == selected);
                    let right = now.as_ref().is_some_and(|now| now.text == expected && now.start == caret && now.end == selected);
                    note(now);
                    if right { OK } else { ERROR }
                }
                other => {
                    log("composer", "WARN", "an edit did not leave the field as asked");
                    note(other);
                    ERROR
                }
            }
        }
    }
}

/// Makes an edit for a plugin: waits for the reading thread to make it.
pub(crate) fn edit(json: &str) -> Status {
    if crate::window::handle().is_null() {
        return UNSUPPORTED;
    }
    let (reply, answer) = sync_channel(1);
    {
        let mut wake_state = WAKE.lock().unwrap_or_else(PoisonError::into_inner);
        if wake_state.edits.len() >= 8 {
            return DENIED;
        }
        wake_state.edits.push_back((json.to_owned(), reply));
    }
    wake(Some(Duration::ZERO));
    answer.recv_timeout(Duration::from_secs(10)).unwrap_or(ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn keys_are_read_and_written_back() {
        assert_eq!(Key::parse("Tab").unwrap().name(), "Tab");
        assert_eq!(Key::parse("shift+tab").unwrap().name(), "Shift+Tab");
        assert_eq!(Key::parse("Ctrl+Space").unwrap().name(), "Ctrl+Space");
        assert!(Key::parse("Hyper+Tab").is_err());
        assert!(Key::parse("Shift+Shift+Tab").is_err());
        assert!(parse_keys(r#"["Ctrl+V"]"#).is_err(), "pasting stays Phoenix's");
        assert!(parse_keys(r#"["Tab","tab"]"#).is_err());
        assert_eq!(parse_keys(r#"["Tab","Shift+Tab","Enter","Up","Down","Escape","Ctrl+Space"]"#).unwrap().len(), 7);
    }

    #[test]
    fn caret_stops_keep_graphemes_whole() {
        assert_eq!(caret_stops(&wide("ab")), [0, 1, 2]);
        // An emoji outside the basic plane is two units and one stop.
        assert_eq!(caret_stops(&wide("a😀b")), [0, 1, 3, 4]);
        // e and a combining accent; a family joined by ZWJs; a flag.
        assert_eq!(caret_stops(&wide("e\u{301}x")), [0, 2, 3]);
        assert_eq!(caret_stops(&wide("👩\u{200d}👧!")), [0, 5, 6]);
        assert_eq!(caret_stops(&wide("🇬🇧🇫🇷")), [0, 4, 8]);
    }

    #[test]
    fn an_edit_is_typed_where_it_goes() {
        let text = wide("local x = 1\n");
        // Typing at the caret: just the characters.
        assert_eq!(strokes(&text, (12, 12), (12, 12), "ab", 14, 0), [Stroke::Char(97), Stroke::Char(98)]);
        // Completing "lo" to "local" with the caret after "lo".
        let text = wide("lo");
        let keys = strokes(&text, (2, 2), (0, 2), "local", 5, 0);
        assert_eq!(&keys[..2], [Stroke::Key { code: VK_LEFT, shift: true }; 2]);
        assert_eq!(keys.len(), 2 + 5);
        // A new line is Shift+Enter, and the caret goes back inside "()".
        let keys = strokes(&wide("f("), (2, 2), (2, 2), "\n)", 3, 0);
        assert_eq!(
            keys,
            [Stroke::Key { code: VK_RETURN, shift: true }, Stroke::Char(41), Stroke::Key { code: VK_LEFT, shift: false }]
        );
        // Removing the indent at the start of a line while the caret is
        // later in it: the caret goes to the end of the indent first.
        let text = wide("x\n    y()");
        let keys = strokes(&text, (9, 9), (2, 6), "", 2 + 3, 0);
        let lefts = keys.iter().take_while(|key| **key == Stroke::Key { code: VK_LEFT, shift: false }).count();
        assert_eq!(lefts, 3);
        assert_eq!(keys[lefts..lefts + 4], [Stroke::Key { code: VK_LEFT, shift: true }; 4]);
        assert_eq!(keys[lefts + 4], Stroke::Key { code: VK_BACK, shift: false });
        assert_eq!(keys[lefts + 5..], [Stroke::Key { code: VK_RIGHT, shift: false }; 3]);
        // Typing over the selection as it is.
        assert_eq!(strokes(&wide("abc"), (0, 3), (0, 3), "z", 1, 0), [Stroke::Char(122)]);
        // A call with its argument selected: typed, back to the argument,
        // then Shift+Right over it.
        let keys = strokes(&wide("pri"), (3, 3), (0, 3), "print(x)", 6, 1);
        assert_eq!(keys[keys.len() - 3..], [
            Stroke::Key { code: VK_LEFT, shift: false },
            Stroke::Key { code: VK_LEFT, shift: false },
            Stroke::Key { code: VK_RIGHT, shift: true },
        ]);
    }

    #[test]
    fn edits_are_read_strictly() {
        assert_eq!(
            parse_edit(r#"{"version":3,"start":1,"end":2,"text":"a\nb","caret":4}"#),
            Ok(Asked::Replace { version: 3, from: 1, to: 2, text: "a\nb".into(), caret: 4, select: 0 })
        );
        assert_eq!(
            parse_edit(r#"{"version":3,"start":0,"end":0,"text":"f(a)","caret":2,"select":1}"#),
            Ok(Asked::Replace { version: 3, from: 0, to: 0, text: "f(a)".into(), caret: 2, select: 1 })
        );
        assert!(matches!(parse_edit(r#"{"version":3,"press":"Tab"}"#), Ok(Asked::Press { version: 3, .. })));
        for bad in [
            r#"{"version":3,"start":2,"end":1,"text":"","caret":0}"#,
            r#"{"version":3,"start":0,"end":0,"text":"\t","caret":0}"#,
            r#"{"version":3,"start":0,"end":0,"text":"","caret":0,"colour":1}"#,
            r#"{"start":0,"end":0,"text":"","caret":0}"#,
            r#"{"version":3,"press":"Tab","text":""}"#,
            r#"[]"#,
        ] {
            assert!(parse_edit(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_state_is_json() {
        let field = Field { text: wide("a\"b"), start: 1, end: 2, place: Some((1.0, 2.5, 30.0, 40.0)) };
        let json: Value = serde_json::from_str(&state_json(4, Some(&field))).unwrap();
        assert_eq!(json["text"], "a\"b");
        assert_eq!(json["start"], 1);
        assert_eq!(json["box"]["y"], 2.5);
        assert_eq!(state_json(5, None), r#"{"version":5,"focused":false}"#);
    }

    #[test]
    fn edits_mark_their_messages() {
        let mut message: MSG = unsafe { std::mem::zeroed() };
        message.message = WM_CHAR;
        message.wParam = 97;
        message.lParam = 1 | MARK;
        assert_eq!(edit_message(&mut message), Some(false));
        assert_eq!(message.lParam, 1, "Phoenix sees the message without the mark");
    }
}
