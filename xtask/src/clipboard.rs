//! The clipboard, for checks of plugins that copy.
//!
//! The hidden test desktop is in the user's own window station, so it shares
//! the user's clipboard. A check takes a [`Saved`] copy first: when it is
//! dropped, whatever the user had copied is put back.

use std::{thread, time::Duration};
use windows::Win32::{
    Foundation::{GlobalFree, HANDLE, HGLOBAL},
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
    },
};

const UNICODE_TEXT: u32 = 13;
/// Formats whose data is not memory: bitmaps, metafiles, palettes. Windows
/// makes them again from the memory formats beside them.
const NOT_MEMORY: &[u32] = &[2, 3, 9, 14];

/// Opens the clipboard, waiting a little for whoever has it open.
fn open() -> bool {
    for _ in 0..20 {
        // SAFETY: no owner window; closed by the caller.
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    false
}

/// A copy of each memory format of a clipboard handle.
fn copy_of(handle: HANDLE) -> Option<Vec<u8>> {
    let memory = HGLOBAL(handle.0);
    // SAFETY: a global memory handle the open clipboard owns, read while
    // locked.
    unsafe {
        let size = GlobalSize(memory);
        let data = GlobalLock(memory);
        if data.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(memory);
        Some(bytes)
    }
}

/// Puts `bytes` on the open clipboard as `format`.
fn put(format: u32, bytes: &[u8]) {
    // SAFETY: memory this allocates and fills; the clipboard owns it once
    // set, and it is freed here if it was not.
    unsafe {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else { return };
        let data = GlobalLock(memory);
        if data.is_null() {
            let _ = GlobalFree(Some(memory));
            return;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(memory);
        if SetClipboardData(format, Some(HANDLE(memory.0))).is_err() {
            let _ = GlobalFree(Some(memory));
        }
    }
}

/// What the clipboard held, put back when dropped.
pub struct Saved(Option<Vec<(u32, Vec<u8>)>>);

impl Saved {
    pub fn take() -> Self {
        let mut formats = Vec::new();
        if !open() {
            println!("The clipboard is busy; what is on it may be replaced.");
            return Self(None);
        }
        let mut format = 0;
        loop {
            // SAFETY: the clipboard is open.
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                break;
            }
            if NOT_MEMORY.contains(&format) {
                continue;
            }
            // SAFETY: the clipboard is open.
            if let Some(bytes) = unsafe { GetClipboardData(format) }.ok().and_then(copy_of) {
                formats.push((format, bytes));
            }
        }
        // SAFETY: opened above.
        let _ = unsafe { CloseClipboard() };
        Self(Some(formats))
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        let Some(formats) = &self.0 else { return };
        if !open() {
            println!("The clipboard could not be put back as it was.");
            return;
        }
        // SAFETY: the clipboard is open.
        let _ = unsafe { EmptyClipboard() };
        for (format, bytes) in formats {
            put(*format, bytes);
        }
        // SAFETY: opened above.
        let _ = unsafe { CloseClipboard() };
    }
}

/// Empties the clipboard, so a copy of what it held before shows as new.
/// Take a [`Saved`] copy first.
pub fn empty() {
    if open() {
        // SAFETY: the clipboard is open, and closed again at once.
        unsafe {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}

/// Puts `text` on the clipboard, for a check that pastes. Take a [`Saved`]
/// copy first.
pub fn set_text(text: &str) -> bool {
    if !open() {
        return false;
    }
    let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    // SAFETY: the clipboard is open, and closed again at once.
    unsafe {
        let _ = EmptyClipboard();
        put(UNICODE_TEXT, &bytes);
        let _ = CloseClipboard();
    }
    true
}

/// The text on the clipboard, if it holds text.
pub fn text() -> Option<String> {
    if !open() {
        return None;
    }
    // SAFETY: the clipboard is open.
    let bytes = unsafe { GetClipboardData(UNICODE_TEXT) }.ok().and_then(copy_of);
    // SAFETY: opened above.
    let _ = unsafe { CloseClipboard() };
    let units: Vec<u16> = bytes?.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    String::from_utf16(&units[..end]).ok()
}
