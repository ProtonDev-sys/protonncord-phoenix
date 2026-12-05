//! `no-middle-click-open`: middle-clicking a link or an image does not open
//! it in the browser, as Equicord's MiddleClickTweaks does with its open
//! scope set to links and media.
//!
//! Phoenix opens what a middle click lands on the way it opens a left
//! click, through its imports of `ShellExecuteW` and `ShellExecuteExW`,
//! sometimes from another thread. Its window messages go through its import
//! of `DispatchMessageW`. The tweak replaces those three imports: while a
//! plugin asks, a middle button message notes the time, any other button
//! or key message clears it, and a shell open within a second of a middle
//! button message is not made.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::{
    ffi::c_void,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const IMPORTS: [(&str, &str); 3] =
    [("user32.dll", "DispatchMessageW"), ("shell32.dll", "ShellExecuteW"), ("shell32.dll", "ShellExecuteExW")];
const WM_KEYDOWN: u32 = 0x0100;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MBUTTONDBLCLK: u32 = 0x0209;
/// How long after a middle button message a shell open counts as its.
const WITHIN: Duration = Duration::from_secs(1);

pub(crate) const TWEAK: Tweak = Tweak {
    title: "No middle-click open",
    sites: &["import_dispatch_message", "import_shell_execute", "import_shell_execute_ex"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_NO_MIDDLE_CLICK_OPEN,
    feature: "client.no-middle-click-open",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

static ON: AtomicBool = AtomicBool::new(false);
static ORIGINALS: [AtomicUsize; 3] = [AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)];
/// Milliseconds from `EPOCH` to the last middle button message, plus one;
/// 0 when another button or key came after it.
static MIDDLE: AtomicU64 = AtomicU64::new(0);
static EPOCH: OnceLock<Instant> = OnceLock::new();

type Dispatch = unsafe extern "system" fn(*const c_void) -> isize;
type Execute = unsafe extern "system" fn(isize, *const u16, *const u16, *const u16, *const u16, i32) -> isize;
type ExecuteEx = unsafe extern "system" fn(*mut u8) -> i32;

fn find(image: &Image) -> Vec<Site> {
    IMPORTS.iter().map(|&(dll, name)| image.find_import(dll, name).ok_or_else(|| format!("Phoenix does not import {name}"))).collect()
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for (&(dll, name), &site) in IMPORTS.iter().zip(sites) {
        if image.find_import(dll, name) != Some(site) {
            return Err(format!("the import slot of {name} moved"));
        }
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    EPOCH.get_or_init(Instant::now);
    let detours = [dispatch as *const () as usize, execute as *const () as usize, execute_ex as *const () as usize];
    for (index, (&site, detour)) in sites.iter().zip(detours).enumerate() {
        let original = image.read_usize(site).filter(|&address| address != 0).ok_or("an import is not bound")?;
        ORIGINALS[index].store(original, Ordering::Release);
        // SAFETY: the detour has the function's signature, and the slot is
        // written whole.
        unsafe { image.patch(site, &detour.to_le_bytes())? };
    }
    Ok(())
}

fn now() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Whether a shell open now comes from a middle click; it counts once.
fn from_a_middle_click() -> bool {
    if !ON.load(Ordering::Relaxed) {
        return false;
    }
    let at = MIDDLE.load(Ordering::Acquire);
    if at == 0 || now().saturating_sub(at) > WITHIN.as_millis() as u64 {
        return false;
    }
    let refused = MIDDLE.compare_exchange(at, 0, Ordering::AcqRel, Ordering::Acquire).is_ok();
    if refused {
        let _ = std::panic::catch_unwind(|| crate::log("client", "INFO", "kept a middle click from opening a link"));
    }
    refused
}

unsafe extern "system" fn dispatch(message: *const c_void) -> isize {
    if ON.load(Ordering::Relaxed) && !message.is_null() {
        // SAFETY: MSG keeps the message at offset 8.
        match unsafe { *(message as *const u8).add(8).cast::<u32>() } {
            WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK => MIDDLE.store(now(), Ordering::Release),
            WM_KEYDOWN | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => MIDDLE.store(0, Ordering::Release),
            _ => {}
        }
    }
    // SAFETY: installed before the slot is used; Phoenix's own argument.
    unsafe { std::mem::transmute::<usize, Dispatch>(ORIGINALS[0].load(Ordering::Acquire))(message) }
}

unsafe extern "system" fn execute(
    window: isize,
    verb: *const u16,
    file: *const u16,
    parameters: *const u16,
    directory: *const u16,
    show: i32,
) -> isize {
    if from_a_middle_click() {
        // Above 32 means success.
        return 42;
    }
    // SAFETY: installed before the slot is used; Phoenix's own arguments.
    unsafe {
        std::mem::transmute::<usize, Execute>(ORIGINALS[1].load(Ordering::Acquire))(window, verb, file, parameters, directory, show)
    }
}

unsafe extern "system" fn execute_ex(info: *mut u8) -> i32 {
    if !info.is_null() && from_a_middle_click() {
        // SAFETY: SHELLEXECUTEINFOW keeps hInstApp at 56.
        unsafe { *(info.add(56) as *mut isize) = 42 };
        return 1;
    }
    // SAFETY: installed before the slot is used; Phoenix's own argument.
    unsafe { std::mem::transmute::<usize, ExecuteEx>(ORIGINALS[2].load(Ordering::Acquire))(info) }
}

fn apply(value: Option<&str>) {
    MIDDLE.store(0, Ordering::Release);
    ON.store(value.is_some(), Ordering::Release);
}
