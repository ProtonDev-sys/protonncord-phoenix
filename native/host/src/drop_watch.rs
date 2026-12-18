//! Watches files dragged onto Phoenix's window, for the log, and brings
//! the window to the front when files are dropped on it.
//!
//! A file dragged from Explorer reaches Phoenix through the `IDropTarget`
//! its window registered with OLE: `DragEnter`, then `DragOver` as the
//! mouse moves, then `Drop` or `DragLeave`. Windows delivers each call as a
//! message Phoenix's UI thread dispatches. Once Phoenix's window has its
//! drop target, the host puts itself in front of `DragEnter`, `DragLeave`
//! and `Drop` in the target's table, logs each drag once, and for a drop
//! where it was called from: the modules and offsets of the UI thread's
//! stack. Nothing about the files is logged but how many there are.
//!
//! Windows leaves the keyboard with the window the files came from. Once
//! Phoenix has taken a drop, the host brings its window to the front and
//! gives the keyboard to the message box, as a click in it does, so the
//! message the files go with can be typed, or sent with Enter, at once. Windows lets only
//! the window with the keyboard hand it on, so for that moment Phoenix's UI
//! thread shares its input with that window's thread.

use crate::log;
use std::{
    ffi::c_void,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use windows_sys::Win32::{
    System::{
        Diagnostics::Debug::RtlCaptureStackBackTrace,
        LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
            GetModuleHandleExW,
        },
    },
    UI::WindowsAndMessaging::GetPropW,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct PointL {
    x: i32,
    y: i32,
}

type Enter = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, PointL, *mut u32) -> i32;
type Leave = unsafe extern "system" fn(*mut c_void) -> i32;

/// Phoenix's own methods, while the host is in front of them.
static OWN_ENTER: AtomicUsize = AtomicUsize::new(0);
static OWN_LEAVE: AtomicUsize = AtomicUsize::new(0);
static OWN_DROP: AtomicUsize = AtomicUsize::new(0);

/// Starts watching once Phoenix's main window has its drop target.
pub(crate) fn watch() {
    let _ = std::thread::Builder::new().name("protoncord-drop-watch".into()).spawn(|| {
        let name: Vec<u16> = "OleDropTargetInterface".encode_utf16().chain([0]).collect();
        for _ in 0..240 {
            let window = crate::window::handle();
            if !window.is_null() {
                // SAFETY: a NUL-terminated name; the property is the
                // window's `IDropTarget`, kept there by RegisterDragDrop.
                let target = unsafe { GetPropW(window, name.as_ptr()) } as usize;
                if target != 0 {
                    install(target);
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        log("drop", "WARN", "Phoenix's window has no drop target to watch");
    });
}

fn install(target: usize) {
    if OWN_DROP.load(Ordering::Acquire) != 0 {
        return;
    }
    let Ok(image) = protoncord_hook::Image::main_module() else { return };
    // SAFETY: the live drop target's table, in Phoenix's image; each slot is
    // written whole after its original is kept.
    unsafe {
        let table = *(target as *const usize);
        for (index, own, detour) in [
            (3, &OWN_ENTER, entered as *const () as usize),
            (5, &OWN_LEAVE, left as *const () as usize),
            (6, &OWN_DROP, dropped as *const () as usize),
        ] {
            let slot = table + index * 8;
            let Some(original) = image.read_usize(slot).filter(|&address| image.is_code(address)) else {
                log("drop", "WARN", "Phoenix's drop target is not where it was expected");
                return;
            };
            own.store(original, Ordering::Release);
            if let Err(error) = image.patch(slot, &detour.to_le_bytes()) {
                log("drop", "WARN", &format!("cannot watch Phoenix's drop target: {error}"));
                return;
            }
        }
    }
    log("drop", "INFO", "files dragged onto Phoenix's window are logged");
}

/// A `STGMEDIUM` holding memory, as `IDataObject::GetData` fills it.
#[repr(C)]
struct Medium {
    tymed: u32,
    memory: *mut c_void,
    release: *mut c_void,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn ReleaseStgMedium(medium: *mut Medium);
}

/// How many files the drag's data holds, or none if it says no.
fn files(data: *mut c_void) -> Option<u32> {
    use windows_sys::Win32::{
        System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
        UI::Shell::DragQueryFileW,
    };
    const CF_HDROP: u16 = 15;
    if data.is_null() {
        return None;
    }
    let format = FORMATETC {
        cfFormat: CF_HDROP,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    // SAFETY: IDataObject::GetData, method 3, of the caller's live object;
    // the medium is released after its files are counted.
    unsafe {
        let mut medium = Medium { tymed: 0, memory: std::ptr::null_mut(), release: std::ptr::null_mut() };
        type GetData = unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut Medium) -> i32;
        let table = *(data as *const *const usize);
        let get: GetData = std::mem::transmute(*table.add(3));
        if get(data, &format, &mut medium) < 0 {
            return None;
        }
        let count = DragQueryFileW(medium.memory, u32::MAX, std::ptr::null_mut(), 0);
        ReleaseStgMedium(&mut medium);
        Some(count)
    }
}

unsafe extern "system" fn entered(this: *mut c_void, data: *mut c_void, keys: u32, at: PointL, effect: *mut u32) -> i32 {
    let count = std::panic::catch_unwind(|| files(data)).ok().flatten();
    // SAFETY: Phoenix's own method, with its own arguments.
    let result = unsafe { std::mem::transmute::<usize, Enter>(OWN_ENTER.load(Ordering::Acquire))(this, data, keys, at, effect) };
    // SAFETY: the effect Phoenix just wrote.
    let effect = if effect.is_null() { 0 } else { unsafe { *effect } };
    let _ = std::panic::catch_unwind(|| {
        let what = count.map_or_else(|| "no files".to_owned(), |count| format!("{count} file(s)"));
        log("drop", "INFO", &format!("a drag of {what} entered Phoenix's window: result {result:#x}, effect {effect}"));
    });
    result
}

unsafe extern "system" fn left(this: *mut c_void) -> i32 {
    // SAFETY: Phoenix's own method, with its own argument.
    let result = unsafe { std::mem::transmute::<usize, Leave>(OWN_LEAVE.load(Ordering::Acquire))(this) };
    let _ = std::panic::catch_unwind(|| log("drop", "INFO", &format!("the drag left Phoenix's window: result {result:#x}")));
    result
}

unsafe extern "system" fn dropped(this: *mut c_void, data: *mut c_void, keys: u32, at: PointL, effect: *mut u32) -> i32 {
    let stack = std::panic::catch_unwind(stack).unwrap_or_default();
    // SAFETY: Phoenix's own method, with its own arguments.
    let result = unsafe { std::mem::transmute::<usize, Enter>(OWN_DROP.load(Ordering::Acquire))(this, data, keys, at, effect) };
    // SAFETY: the effect Phoenix just wrote.
    let taken = !effect.is_null() && unsafe { *effect } != 0;
    let _ = std::panic::catch_unwind(|| {
        log("drop", "INFO", &format!("a drop reached Phoenix's window: result {result:#x}; called from {stack}"));
    });
    // After the call: the drag's source is waiting for it to return.
    if result >= 0 && taken {
        let _ = crate::ui_thread::post(Box::new(bring_forward));
    }
    result
}

/// Brings Phoenix's main window to the front with the keyboard, from the
/// window that has it.
fn bring_forward() {
    use windows_sys::Win32::{
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SW_RESTORE, SetForegroundWindow,
            ShowWindow,
        },
    };
    let window = crate::window::handle();
    if window.is_null() {
        return;
    }
    // SAFETY: Phoenix's own window, on its own thread; the input is shared
    // with the other thread only between the two attach calls.
    let (foreground, brought) = unsafe {
        let foreground = GetForegroundWindow();
        if foreground == window {
            (foreground, true)
        } else {
            let mine = GetCurrentThreadId();
            let theirs = if foreground.is_null() { 0 } else { GetWindowThreadProcessId(foreground, std::ptr::null_mut()) };
            let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, 1) != 0;
            if IsIconic(window) != 0 {
                ShowWindow(window, SW_RESTORE);
            }
            BringWindowToTop(window);
            let brought = SetForegroundWindow(window) != 0;
            if attached {
                AttachThreadInput(mine, theirs, 0);
            }
            (foreground, brought)
        }
    };
    // Nothing has the keyboard on a desktop nobody sees, as under a test.
    if !brought && !foreground.is_null() {
        log("drop", "WARN", "Windows kept Phoenix's window behind after a drop");
    }
    // Waits on Phoenix's thread, so not on it.
    let _ = std::thread::Builder::new().name("protoncord-drop-focus".into()).spawn(|| {
        match crate::composer::focus_message_box() {
            Ok((_, moved, _)) => log(
                "drop",
                "INFO",
                if moved { "the message box has the keyboard after a drop" } else { "the message box kept the keyboard after a drop" },
            ),
            Err(error) => log("drop", "WARN", &format!("the message box could not take the keyboard after a drop: {error:?}")),
        }
    });
}

/// The calling thread's stack as module+offset, innermost first.
pub(crate) fn stack() -> String {
    let mut frames = Vec::new();
    for skip in [2u32, 64, 126, 188] {
        let mut chunk = [std::ptr::null_mut::<c_void>(); 62];
        // SAFETY: a buffer of 62 frames.
        let got = unsafe { RtlCaptureStackBackTrace(skip, 62, chunk.as_mut_ptr(), std::ptr::null_mut()) } as usize;
        frames.extend_from_slice(&chunk[..got]);
        if got < 62 {
            break;
        }
    }
    let named: Vec<String> = frames
        .iter()
        .map(|&frame| {
            let mut module = std::ptr::null_mut();
            // SAFETY: an address looked up, no reference taken.
            let found = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    frame as *const u16,
                    &mut module,
                )
            };
            if found == 0 {
                return format!("?{:#x}", frame as usize);
            }
            let mut name = [0u16; 260];
            // SAFETY: a buffer of its stated length.
            let length = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), 260) } as usize;
            let path = String::from_utf16_lossy(&name[..length]);
            let file = path.rsplit('\\').next().unwrap_or(&path).to_owned();
            format!("{file}+{:#x}", frame as usize - module as usize)
        })
        .collect();
    named.join(" < ")
}
