//! Test input (`PROTONCORD_TEST_INPUT`): lets a test drive a Phoenix whose
//! window the real mouse never reaches, on a desktop nobody sees or under
//! the user's windows.
//!
//! Phoenix takes a click on a row or a button only while it believes the
//! mouse is over its window, and while it believes so it reads the real
//! cursor every frame. Under a test, mouse-leave tracking is never armed,
//! so one posted move keeps the window hovered, and reading the cursor
//! fails, as it does on a desktop without one: Phoenix then goes by the
//! positions of the posted messages, wherever the user's mouse is.

//!
//! Posted key presses carry no modifiers: Phoenix asks `GetKeyState`
//! whether Ctrl is down, and the real keyboard says no. While the test
//! sets the event `Local\ProtonCordTestControl-<pid>`, Ctrl reads as held,
//! so a posted V pastes and a posted A selects everything. Likewise Shift
//! reads as held while `Local\ProtonCordTestShift-<pid>` is set.

use crate::log;
use std::{
    ffi::c_void,
    sync::OnceLock,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// The events that say Ctrl and Shift are held, and `GetKeyState` as
/// Phoenix imported it.
static CONTROL: OnceLock<usize> = OnceLock::new();
static SHIFT: OnceLock<usize> = OnceLock::new();
static GET_KEY_STATE: AtomicUsize = AtomicUsize::new(0);

/// What the event for `key` (`Control` or `Shift`) is called for the
/// Phoenix of `pid`.
fn event_name(key: &str, pid: u32) -> String {
    format!("Local\\ProtonCordTest{key}-{pid}")
}

/// Whether the test holds the key of `event`.
fn held(event: &OnceLock<usize>) -> bool {
    // SAFETY: the event handle lives for the process.
    event.get().is_some_and(|&event| unsafe { WaitForSingleObject(event as _, 0) } == 0)
}

/// Whether this process runs under a test.
pub(crate) fn testing() -> bool {
    std::env::var_os("PROTONCORD_TEST_INPUT").is_some()
}

/// Whether the test holds the modifier `key` (Ctrl or Shift, either side)
/// down, for the host's own reading of the modifiers, which does not go
/// through Phoenix's import.
pub(crate) fn holds(key: u16) -> bool {
    match key {
        0x11 | 0xa2 | 0xa3 => held(&CONTROL),
        0x10 | 0xa0 | 0xa1 => held(&SHIFT),
        _ => false,
    }
}

/// Ctrl and Shift are down while the test says so; everything else as
/// Windows says.
unsafe extern "system" fn get_key_state(key: i32) -> i16 {
    const VK_SHIFT: i32 = 0x10;
    const VK_CONTROL: i32 = 0x11;
    const VK_LSHIFT: i32 = 0xa0;
    const VK_LCONTROL: i32 = 0xa2;
    const DOWN: i16 = i16::MIN;
    if (matches!(key, VK_CONTROL | VK_LCONTROL) && held(&CONTROL)) || (matches!(key, VK_SHIFT | VK_LSHIFT) && held(&SHIFT)) {
        return DOWN;
    }
    let original = GET_KEY_STATE.load(Ordering::Acquire);
    // SAFETY: Phoenix's own import, of this signature, saved before the
    // slot was replaced.
    let original: unsafe extern "system" fn(i32) -> i16 = unsafe { std::mem::transmute(original) };
    unsafe { original(key) }
}

/// Makes the event and puts `get_key_state` in Phoenix's import of it.
fn hold_control(image: &protoncord_hook::Image) {
    let Some(slot) = image.find_import("user32.dll", "GetKeyState") else {
        log("test-input", "ERROR", "Phoenix does not import GetKeyState");
        return;
    };
    for (key, held) in [("Control", &CONTROL), ("Shift", &SHIFT)] {
        let name: Vec<u16> = event_name(key, std::process::id()).encode_utf16().chain([0]).collect();
        // SAFETY: a manual-reset event, not signalled, with a valid name.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        if event.is_null() {
            log("test-input", "ERROR", &format!("cannot make the event that holds {key}"));
            return;
        }
        let _ = held.set(event as usize);
    }
    // SAFETY: the import slot is a readable pointer-sized word of the image.
    GET_KEY_STATE.store(unsafe { (slot as *const usize).read_unaligned() }, Ordering::Release);
    // SAFETY: replaces an import slot with a function of the same signature,
    // before Phoenix has started; the original is saved above.
    if let Err(error) = unsafe { image.patch(slot, &(get_key_state as *const () as usize).to_le_bytes()) } {
        log("test-input", "ERROR", &format!("cannot hook GetKeyState: {error}"));
    }
}

/// Claims the mouse will be reported leaving, and never reports it.
unsafe extern "system" fn track_mouse_event(_: *mut c_void) -> i32 {
    1
}

/// There is no cursor to read.
unsafe extern "system" fn get_cursor_pos(_: *mut c_void) -> i32 {
    0
}

pub fn install() {
    if !testing() {
        return;
    }
    let Ok(image) = protoncord_hook::Image::main_module() else {
        return;
    };
    for (name, detour) in [
        ("TrackMouseEvent", track_mouse_event as *const () as usize),
        ("GetCursorPos", get_cursor_pos as *const () as usize),
    ] {
        let Some(slot) = image.find_import("user32.dll", name) else {
            log("test-input", "ERROR", &format!("Phoenix does not import {name}"));
            return;
        };
        // SAFETY: replaces an import slot with a function of the same
        // signature, before Phoenix has started.
        if let Err(error) = unsafe { image.patch(slot, &detour.to_le_bytes()) } {
            log("test-input", "ERROR", &format!("cannot hook {name}: {error}"));
            return;
        }
    }
    hold_control(&image);
    log("test-input", "INFO", "posted mouse input is taken as the mouse's own");
}
