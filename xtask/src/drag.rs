//! A real drag of a file, made with Windows' own `DoDragDrop` as Explorer
//! makes it, on the hidden test desktop, where no mouse reaches.
//!
//! `DoDragDrop` follows the mouse: it reads where the cursor is and finds
//! the window under it. On the hidden desktop there is no cursor to read,
//! so while a drag runs, this process's `GetCursorPos`,
//! `GetPhysicalCursorPos` and `GetMessagePos` answer with the point the
//! drag is at. Only this process is changed: Phoenix, the drag's target, is
//! reached by Windows the way it is reached from Explorer. The drag's
//! source here lets go when told to, whatever the buttons say.

use std::{
    path::Path,
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, WPARAM},
        System::{
            Com::IDataObject,
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Memory::{PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, VirtualProtect},
            Ole::{
                DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DoDragDrop, IDropSource, IDropSource_Impl,
                OleInitialize, OleUninitialize,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
            Threading::GetCurrentThreadId,
        },
        UI::{
            Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName},
            WindowsAndMessaging::{EnumThreadWindows, PostMessageW, PostThreadMessageW, WM_LBUTTONUP, WM_MOUSEMOVE},
        },
    },
    core::{BOOL, HRESULT, HSTRING, implement, w},
};

static X: AtomicI32 = AtomicI32::new(0);
static Y: AtomicI32 = AtomicI32::new(0);
static LET_GO: AtomicBool = AtomicBool::new(false);
static ASKED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const DRAGDROP_S_DROP: HRESULT = HRESULT(0x0004_0100);
const DRAGDROP_S_CANCEL: HRESULT = HRESULT(0x0004_0101);
const DRAGDROP_S_USEDEFAULTCURSORS: HRESULT = HRESULT(0x0004_0102);

#[implement(IDropSource)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, _keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if LET_GO.load(Ordering::Acquire) {
            DRAGDROP_S_DROP
        } else {
            HRESULT(0)
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

unsafe extern "system" fn cursor(point: *mut POINT) -> BOOL {
    ASKED.fetch_add(1, Ordering::Relaxed);
    if point.is_null() {
        return BOOL(0);
    }
    // SAFETY: the caller's out value.
    unsafe { *point = POINT { x: X.load(Ordering::Acquire), y: Y.load(Ordering::Acquire) } };
    BOOL(1)
}

static OWN_PEEK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static OWN_GET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Sets the point of a message the drag's loop takes to where the drag is.
unsafe fn at_the_drag(message: *mut windows::Win32::UI::WindowsAndMessaging::MSG) {
    if !message.is_null() {
        // SAFETY: the message the caller was given.
        unsafe { (*message).pt = POINT { x: X.load(Ordering::Acquire), y: Y.load(Ordering::Acquire) } };
    }
}

unsafe extern "system" fn peek(message: *mut windows::Win32::UI::WindowsAndMessaging::MSG, window: HWND, low: u32, high: u32, remove: u32) -> BOOL {
    // SAFETY: user32's own, with the caller's arguments.
    let got = unsafe {
        let own: unsafe extern "system" fn(*mut windows::Win32::UI::WindowsAndMessaging::MSG, HWND, u32, u32, u32) -> BOOL =
            std::mem::transmute(OWN_PEEK.load(Ordering::Acquire));
        own(message, window, low, high, remove)
    };
    if got.as_bool() {
        // SAFETY: the message just taken.
        unsafe { at_the_drag(message) };
    }
    got
}

unsafe extern "system" fn get(message: *mut windows::Win32::UI::WindowsAndMessaging::MSG, window: HWND, low: u32, high: u32) -> BOOL {
    // SAFETY: user32's own, with the caller's arguments.
    let got = unsafe {
        let own: unsafe extern "system" fn(*mut windows::Win32::UI::WindowsAndMessaging::MSG, HWND, u32, u32) -> BOOL =
            std::mem::transmute(OWN_GET.load(Ordering::Acquire));
        own(message, window, low, high)
    };
    if got.0 > 0 {
        // SAFETY: the message just taken.
        unsafe { at_the_drag(message) };
    }
    got
}

/// Points ole32's imports of the cursor and of the message queue at this
/// module's, which answer with where the drag is.
fn steer_ole() -> Result<(), String> {
    // SAFETY: ole32 is loaded by OleInitialize before this runs.
    let ole = unsafe { GetModuleHandleW(w!("ole32.dll")) }.map_err(|error| error.to_string())?;
    // SAFETY: a loaded module's base.
    let image = unsafe { protoncord_hook::Image::at(ole.0 as usize) }?;
    let mut steered = Vec::new();
    for dll in ["USER32.dll", "ext-ms-win-ntuser-message-l1-1-0.dll", "ext-ms-win-ntuser-mouse-l1-1-0.dll", "api-ms-win-ntuser-mouse-l1-1-0.dll"] {
        for (name, detour, own) in [
            ("GetCursorPos", cursor as *const () as usize, None),
            ("PeekMessageW", peek as *const () as usize, Some(&OWN_PEEK)),
            ("GetMessageW", get as *const () as usize, Some(&OWN_GET)),
        ] {
            let Some(slot) = image.find_import(dll, name) else { continue };
            if let Some(own) = own {
                own.store(image.read_usize(slot).unwrap_or(0), Ordering::Release);
            }
            // SAFETY: an import slot of ole32, written whole before the drag.
            unsafe { image.patch(slot, &detour.to_le_bytes()) }?;
            steered.push(format!("{dll}!{name}"));
        }
    }
    println!("  here: ole32's imports steered: {steered:?}");
    Ok(())
}

unsafe extern "system" fn message_position() -> u32 {
    let (x, y) = (X.load(Ordering::Acquire), Y.load(Ordering::Acquire));
    ((y as u32 & 0xffff) << 16) | (x as u32 & 0xffff)
}

/// Has user32's `name` in this process jump to `detour`.
fn replace(name: &[u8], detour: usize) -> Result<(), String> {
    // SAFETY: user32 is loaded; the function's first twelve bytes are
    // replaced whole by `mov rax, detour; jmp rax`, before the drag starts.
    unsafe {
        let user32 = GetModuleHandleW(w!("user32.dll")).map_err(|error| error.to_string())?;
        let function = GetProcAddress(user32, windows::core::PCSTR(name.as_ptr()))
            .ok_or_else(|| format!("user32 has no {}", String::from_utf8_lossy(&name[..name.len() - 1])))?
            as usize;
        let mut code = vec![0x48, 0xB8];
        code.extend_from_slice(&detour.to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xE0]);
        let mut previous = PAGE_PROTECTION_FLAGS(0);
        VirtualProtect(function as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut previous).map_err(|error| error.to_string())?;
        std::ptr::copy_nonoverlapping(code.as_ptr(), function as *mut u8, code.len());
        let _ = VirtualProtect(function as *const _, code.len(), previous, &mut previous);
    }
    Ok(())
}

/// Tells the drag's loop on `thread` the mouse moved, or with `up` that
/// its button was let go.
fn nudge(thread: u32, up: bool) {
    let message = if up { WM_LBUTTONUP } else { WM_MOUSEMOVE };
    unsafe extern "system" fn each(window: HWND, message: LPARAM) -> BOOL {
        // SAFETY: a message posted to a window of the drag's thread.
        let _ = unsafe { PostMessageW(Some(window), message.0 as u32, WPARAM(0), LPARAM(0)) };
        BOOL(1)
    }
    // SAFETY: posts to the drag's thread and its windows.
    unsafe {
        let _ = EnumThreadWindows(thread, Some(each), LPARAM(message as isize));
        let _ = PostThreadMessageW(thread, message, WPARAM(0), LPARAM(0));
    }
}

/// Drags `file` through the screen `points`, a quarter of a second apart,
/// and lets go over the last. The effect the target chose, as Windows
/// reports it to the source.
pub fn drag(file: &Path, points: &[(i32, i32)]) -> Result<u32, String> {
    let (first, rest) = points.split_first().ok_or("no points to drag through")?;
    X.store(first.0, Ordering::Release);
    Y.store(first.1, Ordering::Release);
    LET_GO.store(false, Ordering::Release);
    replace(b"GetCursorPos\0", cursor as *const () as usize)?;
    replace(b"GetPhysicalCursorPos\0", cursor as *const () as usize)?;
    replace(b"GetMessagePos\0", message_position as *const () as usize)?;
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, WindowFromPoint};
        // SAFETY: plain queries.
        let (window, pid) = unsafe {
            let window = WindowFromPoint(POINT { x: first.0, y: first.1 });
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            (window, pid)
        };
        println!("  here: the window at {}, {} is {:?} of process {pid}", first.0, first.1, window.0);
    }
    let rest = rest.to_vec();
    let (sender, receiver) = std::sync::mpsc::channel::<u32>();
    let driver = thread::spawn(move || {
        let Ok(thread) = receiver.recv() else { return };
        thread::sleep(Duration::from_millis(400));
        nudge(thread, false);
        for &(x, y) in &rest {
            thread::sleep(Duration::from_millis(250));
            X.store(x, Ordering::Release);
            Y.store(y, Ordering::Release);
            nudge(thread, false);
        }
        thread::sleep(Duration::from_secs(1));
        LET_GO.store(true, Ordering::Release);
        nudge(thread, true);
    });
    // SAFETY: OLE on this thread for the drag, undone after; the objects
    // are released when dropped.
    let result = unsafe {
        OleInitialize(None).map_err(|error| format!("OleInitialize: {error}"))?;
        steer_ole()?;
        let outcome = (|| {
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None).map_err(|error| error.to_string())?;
            let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).map_err(|error| error.to_string())?;
            let source: IDropSource = Source.into();
            let _ = sender.send(GetCurrentThreadId());
            let mut effect = DROPEFFECT(0);
            let result = DoDragDrop(&data, &source, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect);
            println!(
                "  here: DoDragDrop returned {:#x}, effect {}; the cursor was read {} times",
                result.0,
                effect.0,
                ASKED.load(Ordering::Relaxed)
            );
            Ok::<u32, String>(effect.0)
        })();
        OleUninitialize();
        outcome
    };
    let _ = driver.join();
    result
}
