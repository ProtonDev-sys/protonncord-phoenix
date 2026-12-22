//! `protoncord.shortcuts`: keyboard shortcuts plugins are told of.
//!
//! A plugin names its chords; the host keeps them and watches the keys
//! Phoenix's UI thread takes from its queue, with a hook on that thread's
//! messages (as `sound.rs` does for key sounds). In an integrated install
//! Ctrl+R uses the same restart as Settings. A key that makes one of
//! the chords is taken from Phoenix, which never sees it, and the plugin
//! is told on a thread of its own. Every other key passes to Phoenix
//! untouched, and no plugin is told of it.
//!
//! The same hook keeps where the mouse last was over Phoenix's window, from
//! the moves Phoenix is sent, for surfaces placed against the mouse
//! (`overlay.rs`). Under a test those are the posted moves; the user's
//! real mouse is never read.

use crate::{
    log,
    overlay::{Handler, Lane},
};
use protoncord_phoenix_api::{CONFLICT, INVALID_ARGUMENT, MAX_SHORTCUTS, OK, SHORTCUT_PRESSED, SHORTCUT_RELEASED, Status};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::MapWindowPoints,
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::GetKeyState,
        WindowsAndMessaging::{CallNextHookEx, MSG, PM_REMOVE, SetWindowsHookExW, WH_GETMESSAGE},
    },
};

pub(crate) const VK_SHIFT: u16 = 0x10;
pub(crate) const VK_CONTROL: u16 = 0x11;
pub(crate) const VK_MENU: u16 = 0x12;
/// Right Alt, which is AltGr on the keyboards that have it.
const VK_RMENU: u16 = 0xa5;

const WM_NULL: u32 = 0x0000;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSELEAVE: u32 = 0x02a3;

const LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W",
    "X", "Y", "Z",
];
const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
const FUNCTIONS: [&str; 24] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15", "F16", "F17", "F18",
    "F19", "F20", "F21", "F22", "F23", "F24",
];
/// The other keys a chord may end in, by name and virtual-key code. The
/// punctuation is where a US keyboard has it.
const NAMED: [(&str, u16); 26] = [
    ("Backspace", 0x08),
    ("Tab", 0x09),
    ("Enter", 0x0d),
    ("Escape", 0x1b),
    ("Space", 0x20),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Insert", 0x2d),
    ("Delete", 0x2e),
    (";", 0xba),
    ("=", 0xbb),
    (",", 0xbc),
    ("-", 0xbd),
    (".", 0xbe),
    ("/", 0xbf),
    ("`", 0xc0),
    ("[", 0xdb),
    ("\\", 0xdc),
    ("]", 0xdd),
    ("'", 0xde),
];

/// A key's name as chords and overlay key events write it, or `None` for a
/// key that has none (modifiers, media keys and the rest).
pub(crate) fn key_name(key: u16) -> Option<&'static str> {
    match key {
        0x41..=0x5a => Some(LETTERS[usize::from(key - 0x41)]),
        0x30..=0x39 => Some(DIGITS[usize::from(key - 0x30)]),
        0x70..=0x87 => Some(FUNCTIONS[usize::from(key - 0x70)]),
        _ => NAMED.iter().find(|(_, code)| *code == key).map(|(name, _)| *name),
    }
}

pub(crate) fn key_code(name: &str) -> Option<u16> {
    let upper = name.to_ascii_uppercase();
    if let Some(at) = LETTERS.iter().position(|letter| *letter == upper) {
        return Some(0x41 + at as u16);
    }
    if let Some(at) = DIGITS.iter().position(|digit| *digit == name) {
        return Some(0x30 + at as u16);
    }
    if let Some(at) = FUNCTIONS.iter().position(|function| *function == upper) {
        return Some(0x70 + at as u16);
    }
    NAMED.iter().find(|(named, _)| named.eq_ignore_ascii_case(name)).map(|(_, code)| *code)
}

/// A chord: modifiers held and the key pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Chord {
    ctrl: bool,
    alt: bool,
    shift: bool,
    key: u16,
}

impl Chord {
    /// Reads `Ctrl+Shift+K` and the like. A chord needs Ctrl or Alt,
    /// unless its key is F1 to F24.
    pub(crate) fn parse(text: &str) -> Result<Self, &'static str> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let key = parts.pop().filter(|key| !key.is_empty()).ok_or("a chord ends in a key")?;
        let mut chord = Self { ctrl: false, alt: false, shift: false, key: key_code(key).ok_or("the key is not one a chord can end in")? };
        for part in parts {
            let held = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => &mut chord.ctrl,
                "alt" => &mut chord.alt,
                "shift" => &mut chord.shift,
                _ => return Err("a modifier is not Ctrl, Alt or Shift"),
            };
            if *held {
                return Err("a modifier is named twice");
            }
            *held = true;
        }
        if !chord.ctrl && !chord.alt && !(0x70..=0x87).contains(&chord.key) {
            return Err("a chord needs Ctrl or Alt, unless its key is F1 to F24");
        }
        Ok(chord)
    }

    pub(crate) fn name(&self) -> String {
        let mut name = String::new();
        for (held, word) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if held {
                name.push_str(word);
            }
        }
        name.push_str(key_name(self.key).unwrap_or("?"));
        name
    }

    fn restart(self) -> bool {
        self.ctrl && !self.alt && !self.shift && self.key == u16::from(b'R')
    }

    /// Chords Windows, Discord or text editing need, which no plugin may take.
    fn reserved(&self) -> bool {
        let Some(key) = key_name(self.key) else { return true };
        let only_ctrl = self.ctrl && !self.alt;
        let only_alt = self.alt && !self.ctrl && !self.shift;
        self.restart()
            || (only_ctrl && !self.shift && matches!(key, "A" | "C" | "V" | "X" | "Z" | "Y" | "Backspace" | "Delete" | "Escape"))
            || (only_ctrl && self.shift && matches!(key, "Z" | "Escape"))
            || (only_alt && matches!(key, "F4" | "Tab" | "Space" | "Escape"))
            || (self.ctrl && self.alt && key == "Delete")
    }
}

/// A chord a plugin has.
struct Registered {
    owner: u64,
    plugin: String,
    id: String,
    chord: Chord,
    title: String,
}

static CHORDS: RwLock<Vec<Registered>> = RwLock::new(Vec::new());
/// Each plugin's handler, and whether it is told the open channel.
static LANES: Mutex<Option<HashMap<u64, (Lane, bool)>>> = Mutex::new(None);

pub(crate) fn available() -> Result<(), String> {
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

/// What a plugin's list of shortcuts asks for: each ID, chord and title.
fn parse(json: &str) -> Result<Vec<(String, Chord, String)>, String> {
    let value: Value = serde_json::from_str(json).map_err(|_| "the shortcuts are not JSON".to_owned())?;
    let list = value.as_array().ok_or("the shortcuts are not a list")?;
    if list.len() > MAX_SHORTCUTS {
        return Err(format!("a plugin has at most {MAX_SHORTCUTS} shortcuts"));
    }
    let mut out: Vec<(String, Chord, String)> = Vec::new();
    for item in list {
        let object = item.as_object().ok_or("a shortcut is not an object")?;
        if let Some(key) = object.keys().find(|key| !matches!(key.as_str(), "id" | "keys" | "title")) {
            return Err(format!("\"{key}\" is not something the host knows"));
        }
        let text = |key: &str| object.get(key).and_then(Value::as_str).ok_or(format!("a shortcut has no \"{key}\""));
        let (id, keys, title) = (text("id")?, text("keys")?, text("title")?);
        if !valid_id(id) {
            return Err("a shortcut's ID is not 1 to 64 printable characters".into());
        }
        if title.trim().is_empty() || title.chars().count() > 100 || title.chars().any(char::is_control) {
            return Err("a shortcut's title is not one line of 1 to 100 characters".into());
        }
        let chord = Chord::parse(keys).map_err(|why| format!("{keys}: {why}"))?;
        if out.iter().any(|(other, taken, _)| other == id || *taken == chord) {
            return Err(format!("{keys} or its ID is listed twice"));
        }
        out.push((id.to_owned(), chord, title.trim().to_owned()));
    }
    Ok(out)
}

/// Replaces a plugin's shortcuts.
pub(crate) fn set(owner: u64, plugin: &str, json: &str) -> Status {
    let wanted = match parse(json) {
        Ok(wanted) => wanted,
        Err(why) => {
            log("shortcuts", "WARN", &format!("a plugin's shortcuts were not taken: {why}"));
            return INVALID_ARGUMENT;
        }
    };
    {
        let mut chords = CHORDS.write().unwrap_or_else(PoisonError::into_inner);
        for (_, chord, _) in &wanted {
            let taken = chords.iter().find(|held| held.owner != owner && held.chord == *chord);
            if chord.reserved() || taken.is_some() {
                let by = taken.map_or("Windows or text editing".to_owned(), |held| held.plugin.clone());
                log("shortcuts", "WARN", &format!("{} is kept for {by}; the plugin's shortcuts were not taken", chord.name()));
                return CONFLICT;
            }
        }
        chords.retain(|held| held.owner != owner);
        for (id, chord, title) in &wanted {
            chords.push(Registered { owner, plugin: plugin.to_owned(), id: id.clone(), chord: *chord, title: title.clone() });
        }
    }
    if !wanted.is_empty() {
        let names: Vec<String> = wanted.iter().map(|(_, chord, _)| chord.name()).collect();
        log("shortcuts", "INFO", &format!("{plugin} has the shortcuts {}", names.join(", ")));
        watch();
    }
    crate::window::refresh();
    OK
}

pub(crate) fn set_handler(owner: u64, handler: Option<Handler>, sees_channel: bool) {
    let lane = handler.and_then(|handler| Lane::new(handler, "protoncord-shortcut-events")).map(|lane| (lane, sees_channel));
    let old = {
        let mut lanes = LANES.lock().unwrap_or_else(PoisonError::into_inner);
        let lanes = lanes.get_or_insert_with(HashMap::new);
        match lane {
            Some(lane) => lanes.insert(owner, lane),
            None => lanes.remove(&owner),
        }
    };
    drop(old);
}

pub(crate) fn revoke(owner: u64) {
    let had = {
        let mut chords = CHORDS.write().unwrap_or_else(PoisonError::into_inner);
        let before = chords.len();
        chords.retain(|held| held.owner != owner);
        before != chords.len()
    };
    let lane = LANES.lock().unwrap_or_else(PoisonError::into_inner).as_mut().and_then(|lanes| lanes.remove(&owner));
    drop(lane);
    if had {
        crate::window::refresh();
    }
}

/// A plugin's shortcuts as its page lists them: each chord and what it does.
pub(crate) fn listed(plugin: &str) -> Vec<(String, String)> {
    CHORDS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|held| held.plugin == plugin)
        .map(|held| (held.chord.name(), held.title.clone()))
        .collect()
}

/// Whether a modifier is held, as Phoenix's UI thread sees the keyboard;
/// under a test, as the test says.
pub(crate) fn held(key: u16) -> bool {
    // SAFETY: only reads the calling thread's key state.
    crate::test_input::modifier(key).unwrap_or_else(|| unsafe { GetKeyState(i32::from(key)) } < 0)
}

/// Tells the plugin whose chord was pressed. Never waits.
fn pressed(chord: Chord) -> bool {
    let found = {
        let chords = CHORDS.read().unwrap_or_else(PoisonError::into_inner);
        chords.iter().find(|held| held.chord == chord).map(|held| (held.owner, held.id.clone()))
    };
    let Some((owner, id)) = found else { return false };
    tell(owner, SHORTCUT_PRESSED, &id, chord);
    if chord.ctrl || chord.alt || chord.shift {
        *ARMED.lock().unwrap_or_else(PoisonError::into_inner) = Some((owner, id, chord));
    }
    if !LOGGED.swap(true, Ordering::Relaxed) || crate::test_input::testing() {
        log("shortcuts", "INFO", &format!("{} was pressed; Phoenix was not given it", chord.name()));
    }
    true
}

/// Tells the plugin `owner` of its chord `id`.
fn tell(owner: u64, kind: u32, id: &str, chord: Chord) {
    let lanes = LANES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((lane, sees_channel)) = lanes.as_ref().and_then(|lanes| lanes.get(&owner)) {
        let channel = if *sees_channel { crate::navigation::current().unwrap_or(0) } else { 0 };
        let json = format!(r#"{{"keys":"{}","channel":"{channel}"}}"#, chord.name().replace('\\', "\\\\"));
        lane.tell(kind, id, json);
    }
}

/// Tells the plugin whose chord was pressed last that its Ctrl or Alt was
/// let go: `key` is Ctrl or Alt. Letting go of Shift is not a release, so
/// Ctrl+Shift+Tab then Ctrl+Tab is one go, as in Windows.
fn released(key: u16) {
    let mut armed = ARMED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((_, _, chord)) = armed.as_ref() else { return };
    let part = match key {
        VK_CONTROL => chord.ctrl,
        VK_MENU => chord.alt,
        _ => false,
    };
    if let Some((owner, id, chord)) = armed.take_if(|_| part) {
        drop(armed);
        tell(owner, SHORTCUT_RELEASED, &id, chord);
        if crate::test_input::testing() {
            log("shortcuts", "INFO", &format!("{} was let go", chord.name()));
        }
    }
}

static LOGGED: AtomicBool = AtomicBool::new(false);
/// The chord pressed last, until its Ctrl or Alt is let go.
static ARMED: Mutex<Option<(u64, String, Chord)>> = Mutex::new(None);

/// Where the mouse last was over Phoenix's main window, in its client
/// pixels, packed; `NO_POINTER` when it is not over it.
static POINTER: AtomicI64 = AtomicI64::new(NO_POINTER);
const NO_POINTER: i64 = i64::MIN;

/// Where the mouse last was over Phoenix's main window, in its pixels.
pub(crate) fn pointer() -> Option<(i32, i32)> {
    let packed = POINTER.load(Ordering::Relaxed);
    (packed != NO_POINTER).then_some(((packed >> 32) as i32, packed as i32))
}

static ROUTE_RESTART: AtomicBool = AtomicBool::new(false);

/// Integrated Phoenix restarts its versioned executable directly, skipping
/// the installed launcher. Standalone and portable clients keep their own
/// restart behaviour. This must work even with every plugin switched off.
pub(crate) fn watch_restart() {
    if std::env::var_os("PROTONCORD_HOME").is_none()
        && std::env::current_exe().ok().and_then(|exe| protoncord_hook::location::launcher_for(&exe)).is_some()
    {
        ROUTE_RESTART.store(true, Ordering::Release);
        watch();
    }
}

static HOOK: AtomicUsize = AtomicUsize::new(0);
static WIRING: AtomicBool = AtomicBool::new(false);

/// Hooks the messages Phoenix's UI thread takes, once its window is there.
pub(crate) fn watch() {
    if HOOK.load(Ordering::Acquire) != 0 || WIRING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("protoncord-shortcut-keys".into()).spawn(|| {
        for _ in 0..600 {
            if HOOK.load(Ordering::Acquire) != 0 {
                return;
            }
            let _ = crate::ui_thread::post(Box::new(|| {
                if HOOK.load(Ordering::Acquire) != 0 {
                    return;
                }
                // SAFETY: a hook on this thread's own messages; `hook`
                // passes on every message that is not a plugin's chord.
                let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(hook), std::ptr::null_mut(), GetCurrentThreadId()) };
                if hook.is_null() {
                    log("shortcuts", "WARN", "shortcuts could not hook Phoenix's UI thread");
                } else {
                    HOOK.store(hook as usize, Ordering::Release);
                    log("shortcuts", "INFO", "shortcuts watch the keys pressed in Phoenix's windows");
                }
            }));
            std::thread::sleep(Duration::from_millis(500));
        }
        log("shortcuts", "WARN", "shortcuts could not reach Phoenix's UI thread");
        WIRING.store(false, Ordering::Release);
    });
}

/// The chord a key press is, with `held` saying which keys are down; none
/// for a modifier alone and for anything typed with AltGr. Windows sends
/// AltGr as right Alt with a left Ctrl of its own, so without this a
/// plugin's Ctrl+Alt+Q would take the "@" of a German keyboard.
fn chord_of(message: &MSG, held: impl Fn(u16) -> bool) -> Option<Chord> {
    let key = message.wParam as u16;
    if matches!(key, VK_SHIFT | VK_CONTROL | VK_MENU) || !(0x08..=0xfe).contains(&key) || held(VK_RMENU) {
        return None;
    }
    let alt = (message.message == WM_SYSKEYDOWN && message.lParam & (1 << 29) != 0) || held(VK_MENU);
    Some(Chord { ctrl: held(VK_CONTROL), alt, shift: held(VK_SHIFT), key })
}

/// What the hook does with a message Phoenix takes: whether it was a
/// plugin's chord, which Phoenix is then not given.
fn take(message: &MSG) -> bool {
    match message.message {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let Some(chord) = chord_of(message, held) else { return false };
            let repeat = message.lParam & (1 << 30) != 0;
            if chord.restart() && ROUTE_RESTART.load(Ordering::Acquire)
                && message.hwnd == crate::window::handle()
            {
                if !repeat && let Err(error) = crate::update::restart() {
                    log("restart", "ERROR", &error);
                    let _ = crate::window::balloon(0x5253, "ProtonnCord", "Restart failed", &error);
                }
                return true;
            }
            if repeat {
                // A held chord is told once, and its repeats are not
                // Phoenix's either.
                return CHORDS.read().unwrap_or_else(PoisonError::into_inner).iter().any(|held| held.chord == chord);
            }
            pressed(chord)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let key = message.wParam as u16;
            if matches!(key, VK_CONTROL | VK_MENU) {
                released(key);
            }
            false
        }
        WM_MOUSEMOVE => {
            let main = crate::window::handle();
            let mut point = POINT { x: i32::from(message.lParam as u16 as i16), y: i32::from((message.lParam >> 16) as u16 as i16) };
            if !main.is_null() && message.hwnd != main {
                // SAFETY: converts between two windows of this thread.
                unsafe { MapWindowPoints(message.hwnd, main, &mut point, 1) };
            }
            POINTER.store((i64::from(point.x) << 32) | i64::from(point.y as u32), Ordering::Relaxed);
            false
        }
        WM_MOUSELEAVE => {
            if message.hwnd == crate::window::handle() {
                POINTER.store(NO_POINTER, Ordering::Relaxed);
            }
            false
        }
        _ => false,
    }
}

unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Only a message taken from the queue, not one only looked at.
    if code >= 0 && wparam == PM_REMOVE as usize && lparam != 0 {
        // SAFETY: for WH_GETMESSAGE, `lparam` is the message taken, which
        // the hook may change.
        let message = unsafe { &mut *(lparam as *mut MSG) };
        // An edit's own keys go to Phoenix as they are (`fields.rs`); then
        // plugins' chords, then the keys plugins take in a text field.
        let taken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::fields::edit_message(message).unwrap_or_else(|| take(message) || crate::fields::take(message))
        }));
        if taken.unwrap_or(false) {
            message.message = WM_NULL;
        }
    }
    // SAFETY: passes the message on to any other hook.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_are_read_and_written_back() {
        let chord = Chord::parse("ctrl+shift+k").unwrap();
        assert_eq!(chord.name(), "Ctrl+Shift+K");
        assert_eq!(Chord::parse("Shift + Alt + F5").unwrap().name(), "Alt+Shift+F5");
        assert_eq!(Chord::parse("F13").unwrap().name(), "F13");
        assert_eq!(Chord::parse("Ctrl+/").unwrap().name(), "Ctrl+/");
        assert_eq!(Chord::parse("Control+PageDown").unwrap().name(), "Ctrl+PageDown");
        for bad in ["K", "Shift+K", "Ctrl+", "Ctrl+Ctrl+K", "Win+K", "Ctrl+Shift", "Ctrl+Pause", ""] {
            assert!(Chord::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_plain_ctrl_r_requests_restart() {
        let message = MSG { message: WM_KEYDOWN, wParam: b'R' as usize, ..Default::default() };
        for keys in [vec![], vec![VK_CONTROL], vec![VK_CONTROL, VK_SHIFT],
            vec![VK_MENU], vec![VK_CONTROL, VK_MENU], vec![VK_CONTROL, VK_RMENU]]
        {
            let chord = chord_of(&message, |key| keys.contains(&key));
            assert_eq!(chord.is_some_and(Chord::restart), keys == [VK_CONTROL]);
        }
        assert!(!Chord::parse("Ctrl+Q").unwrap().restart());
    }

    #[test]
    fn windows_and_editing_keep_their_chords() {
        for kept in ["Ctrl+R", "Ctrl+C", "Ctrl+V", "Ctrl+Shift+Z", "Alt+F4", "Alt+Tab", "Ctrl+Alt+Delete", "Ctrl+Escape"] {
            assert!(Chord::parse(kept).unwrap().reserved(), "{kept}");
        }
        for free in ["Ctrl+Shift+R", "Ctrl+Alt+R", "Ctrl+Shift+K", "Ctrl+K", "Alt+Shift+Tab", "Ctrl+Shift+C", "F13"] {
            assert!(!Chord::parse(free).unwrap().reserved(), "{free}");
        }
    }

    #[test]
    fn altgr_keeps_typing_and_left_alt_makes_a_chord() {
        let press = |message: u32, key: u16, alt_flag: bool| {
            // SAFETY: MSG is plain data, for which all zeros is valid.
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            msg.message = message;
            msg.wParam = usize::from(key);
            msg.lParam = if alt_flag { 1 << 29 } else { 0 };
            msg
        };
        const VK_LCONTROL: u16 = 0xa2;
        const VK_LMENU: u16 = 0xa4;
        // German AltGr+Q ("@") and Polish AltGr+A ("ą"): right Alt with
        // the left Ctrl Windows adds.
        let altgr = |key: u16| matches!(key, VK_CONTROL | VK_LCONTROL | VK_MENU | VK_RMENU);
        assert_eq!(chord_of(&press(WM_KEYDOWN, 0x51, false), altgr), None);
        assert_eq!(chord_of(&press(WM_KEYDOWN, 0x41, false), altgr), None);
        assert_eq!(chord_of(&press(WM_SYSKEYDOWN, 0x45, true), altgr), None);
        let left = |key: u16| matches!(key, VK_CONTROL | VK_LCONTROL | VK_MENU | VK_LMENU);
        assert_eq!(chord_of(&press(WM_KEYDOWN, 0x51, false), left).map(|chord| chord.name()).as_deref(), Some("Ctrl+Alt+Q"));
        let alt = |key: u16| matches!(key, VK_MENU | VK_LMENU);
        assert_eq!(chord_of(&press(WM_SYSKEYDOWN, 0x51, true), alt).map(|chord| chord.name()).as_deref(), Some("Alt+Q"));
        assert_eq!(chord_of(&press(WM_KEYDOWN, VK_CONTROL, false), left), None);
    }

    #[test]
    fn every_key_name_reads_back() {
        for key in 0..=0xffu16 {
            if let Some(name) = key_name(key) {
                assert_eq!(key_code(name), Some(key), "{name}");
            }
        }
        assert_eq!(key_name(VK_SHIFT), None);
    }

    #[test]
    fn a_plugins_list_is_read_strictly_and_chords_are_its_alone() {
        let list = parse(r#"[{"id":"open","keys":"Ctrl+Shift+P","title":"Open the palette"}]"#).unwrap();
        assert_eq!(list[0].0, "open");
        assert_eq!(list[0].1.name(), "Ctrl+Shift+P");
        for bad in [
            r#"[{"id":"open","keys":"P","title":"x"}]"#,
            r#"[{"id":"","keys":"Ctrl+P","title":"x"}]"#,
            r#"[{"id":"a","keys":"Ctrl+P","title":""}]"#,
            r#"[{"id":"a","keys":"Ctrl+P","title":"x","colour":1}]"#,
            r#"[{"id":"a","keys":"Ctrl+P","title":"x"},{"id":"b","keys":"control+p","title":"y"}]"#,
            r#"{"id":"a"}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let (first, second) = (0xabc0_0001, 0xabc0_0002);
        assert_eq!(set(first, "one", r#"[{"id":"a","keys":"Ctrl+Alt+F9","title":"x"}]"#), OK);
        assert_eq!(set(second, "two", r#"[{"id":"b","keys":"Ctrl+Alt+F9","title":"y"}]"#), CONFLICT);
        assert_eq!(set(second, "two", r#"[{"id":"b","keys":"Ctrl+C","title":"y"}]"#), CONFLICT);
        assert_eq!(listed("one"), [("Ctrl+Alt+F9".to_owned(), "x".to_owned())]);
        revoke(first);
        assert!(listed("one").is_empty());
        assert_eq!(set(second, "two", r#"[{"id":"b","keys":"Ctrl+Alt+F9","title":"y"}]"#), OK);
        revoke(second);
    }
}
