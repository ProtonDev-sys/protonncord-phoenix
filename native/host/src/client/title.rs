//! `title`: the window says the plugin's text where Phoenix's title says
//! "Discord", as Equicord's Title does to the page title.
//!
//! Phoenix titles each window through `SetWindowTextW`, as
//! "#general | Server - Discord", or "Discord" alone, and again whenever
//! the conversation changes. The tweak's site is that function's slot in
//! Phoenix's import table: every title passes through it and is changed on
//! its way when a plugin asks. The last title Phoenix gave each window is
//! kept, so a change of text, or turning the tweak off, retitles the
//! windows at once.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::{
    collections::HashMap,
    sync::{
        Mutex, PoisonError, RwLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    UI::WindowsAndMessaging::IsWindow,
};

const DLL: &str = "user32.dll";
const FUNCTION: &str = "SetWindowTextW";
/// The name in Phoenix's titles the plugin's text replaces.
const NAME: &str = "Discord";

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Window title",
    sites: &["import_set_window_text"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_TITLE,
    feature: "client.title",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: accepts,
    apply,
};

type SetWindowText = unsafe extern "system" fn(HWND, *const u16) -> i32;

/// `SetWindowTextW` itself.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The plugin's text, while one asks.
static TEXT: RwLock<Option<String>> = RwLock::new(None);
/// The title Phoenix last gave each window, by handle.
static TITLES: Mutex<Option<HashMap<usize, String>>> = Mutex::new(None);

fn find(image: &Image) -> Vec<Site> {
    vec![image.find_import(DLL, FUNCTION).ok_or_else(|| format!("Phoenix does not import {FUNCTION}"))]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if image.find_import(DLL, FUNCTION) == Some(sites[0]) {
        Ok(())
    } else {
        Err(format!("the import slot of {FUNCTION} moved"))
    }
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let dll: Vec<u16> = DLL.encode_utf16().chain([0]).collect();
    // SAFETY: Phoenix imports from user32, so it is loaded; the names are
    // NUL-terminated.
    let original = unsafe { GetProcAddress(GetModuleHandleW(dll.as_ptr()), c"SetWindowTextW".as_ptr().cast()) }
        .ok_or_else(|| format!("{DLL} has no {FUNCTION}"))?;
    ORIGINAL.store(original as usize, Ordering::Release);
    let detour = set_window_text as *const () as usize;
    // SAFETY: the caller guarantees nothing calls through the slot yet; the
    // detour has the function's signature.
    unsafe { image.patch(sites[0], &detour.to_le_bytes()) }
}

fn accepts(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains(['\0', '\r', '\n'])
}

/// `title` with the plugin's text for Phoenix's name, if it names it where
/// Phoenix puts it: alone, or after the last " - " or " | ".
fn retitle(title: &str, text: &str) -> Option<String> {
    if title == NAME {
        return Some(text.to_owned());
    }
    [" - ", " | "]
        .iter()
        .find_map(|separator| title.strip_suffix(NAME)?.strip_suffix(separator).map(|rest| format!("{rest}{separator}{text}")))
}

unsafe extern "system" fn set_window_text(window: HWND, text: *const u16) -> i32 {
    // SAFETY: installed only once ORIGINAL holds the real function.
    let original: SetWindowText = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let changed = std::panic::catch_unwind(|| {
        // SAFETY: Phoenix's title, NUL-terminated.
        let title = unsafe { wide(text) }?;
        let mut titles = TITLES.lock().unwrap_or_else(PoisonError::into_inner);
        let titles = titles.get_or_insert_with(HashMap::new);
        // Windows Phoenix has closed since.
        // SAFETY: only asks whether a handle names a window.
        titles.retain(|&handle, _| unsafe { IsWindow(handle as HWND) } != 0);
        titles.insert(window as usize, title.clone());
        let text = TEXT.read().unwrap_or_else(PoisonError::into_inner);
        retitle(&title, text.as_deref()?)
    })
    .ok()
    .flatten();
    match changed {
        Some(title) => {
            let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
            // SAFETY: the window Phoenix named, with a NUL-terminated title.
            unsafe { original(window, title.as_ptr()) }
        }
        // SAFETY: Phoenix's own call.
        None => unsafe { original(window, text) },
    }
}

/// The NUL-terminated wide string at `text`, at most 4096 units.
unsafe fn wide(text: *const u16) -> Option<String> {
    if text.is_null() {
        return None;
    }
    let mut length = 0;
    // SAFETY: the caller's string is NUL-terminated.
    unsafe {
        while length < 4096 && *text.add(length) != 0 {
            length += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(text, length)))
    }
}

fn apply(text: Option<&str>) {
    *TEXT.write().unwrap_or_else(PoisonError::into_inner) = text.map(str::to_owned);
    let windows: Vec<(usize, String)> = TITLES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|titles| titles.iter().map(|(&window, title)| (window, title.clone())).collect())
        .unwrap_or_default();
    let original = ORIGINAL.load(Ordering::Acquire);
    if windows.is_empty() || original == 0 {
        return;
    }
    let text = text.map(str::to_owned);
    // Titling another thread's window waits for that thread, which may be
    // waiting on the plugin that asked.
    let _ = std::thread::Builder::new().name("protoncord-title".into()).spawn(move || {
        // SAFETY: the real `SetWindowTextW`.
        let original: SetWindowText = unsafe { std::mem::transmute(original) };
        for (window, title) in windows {
            let shown = text.as_deref().and_then(|text| retitle(&title, text)).unwrap_or(title);
            let shown: Vec<u16> = shown.encode_utf16().chain([0]).collect();
            // SAFETY: a window handle Phoenix titled; a gone window fails.
            unsafe { original(window as HWND, shown.as_ptr()) };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::retitle;

    #[test]
    fn only_the_name_where_phoenix_puts_it_changes() {
        assert_eq!(retitle("Discord", "Mine").as_deref(), Some("Mine"));
        assert_eq!(retitle("#general | Server - Discord", "Mine").as_deref(), Some("#general | Server - Mine"));
        assert_eq!(retitle("Friends | Discord", "Mine").as_deref(), Some("Friends | Mine"));
        assert_eq!(retitle("Discord - #general", "Mine"), None);
        assert_eq!(retitle("NotDiscord", "Mine"), None);
        assert_eq!(retitle("Discord Updater", "Mine"), None);
    }

    #[test]
    fn a_title_needs_words() {
        assert!(super::accepts("ProtonnCord"));
        assert!(!super::accepts("  "));
        assert!(!super::accepts("two\nlines"));
    }
}
