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

use crate::log;
use std::ffi::c_void;

/// Claims the mouse will be reported leaving, and never reports it.
unsafe extern "system" fn track_mouse_event(_: *mut c_void) -> i32 {
    1
}

/// There is no cursor to read.
unsafe extern "system" fn get_cursor_pos(_: *mut c_void) -> i32 {
    0
}

pub fn install() {
    if std::env::var_os("PROTONCORD_TEST_INPUT").is_none() {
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
    log("test-input", "INFO", "posted mouse input is taken as the mouse's own");
}
