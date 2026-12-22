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
//!
//! What the user holds on the real keyboard never counts: Windows can put
//! it in the key state of every thread, and a posted R with the user's Ctrl
//! has Phoenix restart itself. Windows' own key state is asked only while
//! `Local\ProtonCordTestWindowsKeys-<pid>` is set, by a test of just that.
//!
//! An input method (an emoji from Windows' panel, a word composed from
//! several keys) leaves its finished text in the window's input context and
//! says so with `WM_IME_COMPOSITION`. No test can type through one, so the
//! message `ProtonCordTestCompose` has the host do an input method's part:
//! the text the message carries is written into the window's own input
//! context as a finished composition, and the window is told of it. What
//! reads it then is what reads an input method's.
//!
//! A file dragged from Explorer reaches Phoenix through the drop target
//! its window registered with OLE, which no posted message can reach.
//! With `PROTONCORD_TEST_DROP` naming a file, the message
//! `ProtonCordTestDrop` has the host be the drag's source: `wparam` 1
//! enters the window with that file at the client point packed in
//! `lparam`, 2 moves over it, 3 drops it there and 4 leaves. Each step is
//! one call of the window's own `IDropTarget`, as OLE makes them. Explorer
//! makes them from its own process, through COM: `wparam` 5 marshals the
//! drop target into `<file>.marshal`, for the test to make the calls from
//! its process the same way.

use crate::log;
use std::{
    ffi::c_void,
    sync::OnceLock,
    sync::atomic::{AtomicU32, AtomicUsize, Ordering},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::ClientToScreen,
        System::Threading::{CreateEventW, WaitForSingleObject},
        UI::{
            Shell::SHCreateItemFromParsingName,
            WindowsAndMessaging::{GetPropW, RegisterWindowMessageW, SendMessageW},
        },
    },
    core::GUID,
};

/// The events that say Ctrl and Shift are held, and that Windows' own key
/// state is to be asked, and `GetKeyState` as Phoenix imported it.
static CONTROL: OnceLock<usize> = OnceLock::new();
static SHIFT: OnceLock<usize> = OnceLock::new();
static WINDOWS_KEYS: OnceLock<usize> = OnceLock::new();
static GET_KEY_STATE: AtomicUsize = AtomicUsize::new(0);

/// The message that has the host compose text, once a test runs.
static COMPOSE: AtomicU32 = AtomicU32::new(0);
/// The message that has the host drag a file over the window, and the
/// `IDataObject` of the drag under way.
static DROP: AtomicU32 = AtomicU32::new(0);
static DRAGGED: AtomicUsize = AtomicUsize::new(0);

const WM_IME_COMPOSITION: u32 = 0x010f;
const GCS_RESULTSTR: isize = 0x0800;
/// Where an `INPUTCONTEXT` keeps the handle of its composition string, and
/// in a `COMPOSITIONSTRING`, its own size, the finished text's length in
/// characters and where the text starts; the header is 25 `u32`s.
const CONTEXT_COMPOSITION: usize = 0x120;
const STRING_SIZE: usize = 0;
const STRING_RESULT_LENGTH: usize = 84;
const STRING_RESULT_AT: usize = 88;
const STRING_HEADER: usize = 100;

#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmGetContext(window: HWND) -> *mut c_void;
    fn ImmReleaseContext(window: HWND, context: *mut c_void) -> i32;
    fn ImmLockIMC(context: *mut c_void) -> *mut u8;
    fn ImmUnlockIMC(context: *mut c_void) -> i32;
    fn ImmCreateIMCC(size: u32) -> *mut c_void;
    fn ImmReSizeIMCC(part: *mut c_void, size: u32) -> *mut c_void;
    fn ImmLockIMCC(part: *mut c_void) -> *mut u8;
    fn ImmUnlockIMCC(part: *mut c_void) -> i32;
}

/// Whether `message` is the test's, asking for text to be composed.
pub(crate) fn composes(message: u32) -> bool {
    let compose = COMPOSE.load(Ordering::Relaxed);
    compose != 0 && compose == message
}

/// Does an input method's part in `window`, on its thread: leaves the text
/// packed in `low` and `high` (up to eight UTF-16 units, the first in the
/// lowest bits, ended by a zero) in the window's input context as a
/// finished composition, and tells the window.
pub(crate) fn compose(window: HWND, low: usize, high: isize) {
    let units: Vec<u16> =
        [low as u64, high as u64].into_iter().flat_map(|word| (0..4).map(move |at| (word >> (16 * at)) as u16)).take_while(|&unit| unit != 0).collect();
    let size = STRING_HEADER + (units.len() + 1) * 2;
    // SAFETY: the window's own input context, locked while it is written;
    // the composition string is made as large as what is written to it.
    let written = unsafe {
        let context = ImmGetContext(window);
        if context.is_null() {
            log("test-input", "ERROR", "the window has no input context to compose in");
            return;
        }
        let input = ImmLockIMC(context);
        let mut written = false;
        if !input.is_null() {
            let slot = input.add(CONTEXT_COMPOSITION).cast::<*mut c_void>();
            let old = slot.read_unaligned();
            let part = if old.is_null() { ImmCreateIMCC(size as u32) } else { ImmReSizeIMCC(old, size as u32) };
            if !part.is_null() {
                slot.write_unaligned(part);
                let string = ImmLockIMCC(part);
                if !string.is_null() {
                    std::ptr::write_bytes(string, 0, size);
                    let set = |at: usize, value: usize| string.add(at).cast::<u32>().write_unaligned(value as u32);
                    set(STRING_SIZE, size);
                    set(STRING_RESULT_LENGTH, units.len());
                    set(STRING_RESULT_AT, STRING_HEADER);
                    std::ptr::copy_nonoverlapping(units.as_ptr(), string.add(STRING_HEADER).cast::<u16>(), units.len());
                    ImmUnlockIMCC(part);
                    written = true;
                }
            }
            ImmUnlockIMC(context);
        }
        ImmReleaseContext(window, context);
        written
    };
    if !written {
        log("test-input", "ERROR", "the window's input context could not be written");
        return;
    }
    log("test-input", "INFO", &format!("composed {} characters, as an input method leaves them", units.len()));
    // SAFETY: a message to the thread's own window, as an input method's.
    unsafe { SendMessageW(window, WM_IME_COMPOSITION, 0, GCS_RESULTSTR) };
}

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

/// Whether the test holds the modifier `key` down: Ctrl or Shift, with the
/// left one of each. `None` when the test does not say, and Windows is to
/// be asked: for a key that is no modifier, for the keys of a plugin's edit
/// of a text field, whose Shift the host set there, for a while of a test
/// of Windows' own key state, and when nothing is tested.
pub(crate) fn modifier(key: u16) -> Option<bool> {
    const VK_SHIFT: u16 = 0x10;
    const VK_CONTROL: u16 = 0x11;
    const VK_MENU: u16 = 0x12;
    const VK_LWIN: u16 = 0x5b;
    const VK_RWIN: u16 = 0x5c;
    const VK_LSHIFT: u16 = 0xa0;
    const VK_RSHIFT: u16 = 0xa1;
    const VK_LCONTROL: u16 = 0xa2;
    const VK_RMENU: u16 = 0xa5;
    // Made only under a test.
    if WINDOWS_KEYS.get().is_none() || held(&WINDOWS_KEYS) || crate::fields::holds_keys() {
        return None;
    }
    match key {
        VK_CONTROL | VK_LCONTROL => Some(held(&CONTROL)),
        VK_SHIFT | VK_LSHIFT => Some(held(&SHIFT)),
        VK_MENU | VK_LWIN | VK_RWIN | VK_RSHIFT..=VK_RMENU => Some(false),
        _ => None,
    }
}

/// The modifiers are down while the test says so; everything else is as
/// Windows says.
unsafe extern "system" fn get_key_state(key: i32) -> i16 {
    const DOWN: i16 = i16::MIN;
    if let Some(down) = u16::try_from(key).ok().and_then(modifier) {
        return if down { DOWN } else { 0 };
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
    for (key, held) in [("Control", &CONTROL), ("Shift", &SHIFT), ("WindowsKeys", &WINDOWS_KEYS)] {
        let name: Vec<u16> = event_name(key, std::process::id()).encode_utf16().chain([0]).collect();
        // SAFETY: a manual-reset event, not signalled, with a valid name.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        if event.is_null() {
            log("test-input", "ERROR", &format!("cannot make the test's event {key}"));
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
    log("test-input", "INFO", &format!("before Phoenix starts, its first thread is in COM's {}", apartment()));
    let name: Vec<u16> = "ProtonCordTestCompose".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name.
    COMPOSE.store(unsafe { RegisterWindowMessageW(name.as_ptr()) }, Ordering::Relaxed);
    if std::env::var_os("PROTONCORD_TEST_DROP").is_some() {
        let name: Vec<u16> = "ProtonCordTestDrop".encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated name.
        DROP.store(unsafe { RegisterWindowMessageW(name.as_ptr()) }, Ordering::Relaxed);
        // The message reaches the host through the procedure `ui_thread`
        // puts in front of Phoenix's window with its first job.
        let _ = std::thread::Builder::new().name("protoncord-test-drop".into()).spawn(|| {
            for _ in 0..600 {
                if crate::ui_thread::post(Box::new(|| {})).is_ok() {
                    log("test-input", "INFO", "a test can drop a file on the window");
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
    }
    log("test-input", "INFO", "posted mouse input is taken as the mouse's own");
}

/// Whether `message` is the test's, asking for a step of a file drag.
pub(crate) fn drops(message: u32) -> bool {
    let drop = DROP.load(Ordering::Relaxed);
    drop != 0 && drop == message
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PointL {
    x: i32,
    y: i32,
}

/// `IID_IShellItem`, `BHID_DataObject` and `IID_IDataObject`.
const IID_SHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
const BHID_DATA_OBJECT: GUID = GUID::from_u128(0xb8c0bd9f_ed24_455c_83e6_d5390c4fe8c4);
const IID_DATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
const MK_LBUTTON: u32 = 1;
/// Copy, move and link: what Explorer offers for a file.
const OFFERED: u32 = 7;

/// The method at `index` of a COM object's table.
unsafe fn method<T: Copy>(object: *mut c_void, index: usize) -> T {
    // SAFETY: the caller's object is live; its first word is its table.
    unsafe {
        let table = *(object as *const *const usize);
        std::mem::transmute_copy::<usize, T>(&*table.add(index))
    }
}

unsafe fn release(object: *mut c_void) {
    if !object.is_null() {
        // SAFETY: IUnknown::Release of a live object.
        unsafe { method::<unsafe extern "system" fn(*mut c_void) -> u32>(object, 2)(object) };
    }
}

/// The shell's `IDataObject` for `path`, as Explorer drags it.
fn data_object(path: &std::ffi::OsStr) -> Result<*mut c_void, String> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.encode_wide().chain([0]).collect();
    let mut item = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path; the item is released below.
    let result = unsafe { SHCreateItemFromParsingName(wide.as_ptr(), std::ptr::null_mut(), &IID_SHELL_ITEM, &mut item) };
    if result < 0 || item.is_null() {
        return Err(format!("the shell has no item for the file ({result:#x})"));
    }
    let mut data = std::ptr::null_mut();
    // SAFETY: IShellItem::BindToHandler, method 3.
    let result = unsafe {
        type Bind = unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> i32;
        let bound = method::<Bind>(item, 3)(item, std::ptr::null_mut(), &BHID_DATA_OBJECT, &IID_DATA_OBJECT, &mut data);
        release(item);
        bound
    };
    if result < 0 || data.is_null() {
        return Err(format!("the shell item gave no data object ({result:#x})"));
    }
    Ok(data)
}

/// Does step `step` of the test's file drag over `window`, on its thread,
/// at the client point packed in `lparam`.
pub(crate) fn drop_step(window: HWND, step: usize, lparam: isize) {
    let Some(path) = std::env::var_os("PROTONCORD_TEST_DROP") else { return };
    let mut point = POINT { x: i32::from(lparam as u16 as i16), y: i32::from((lparam >> 16) as u16 as i16) };
    // SAFETY: the thread's own window.
    unsafe { ClientToScreen(window, &mut point) };
    let at = PointL { x: point.x, y: point.y };
    let name: Vec<u16> = "OleDropTargetInterface".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; the property is the window's
    // `IDropTarget`, which RegisterDragDrop keeps there for the window's
    // own process.
    let target = unsafe { GetPropW(window, name.as_ptr()) } as *mut c_void;
    if target.is_null() {
        log("test-input", "ERROR", "the window has no drop target");
        return;
    }
    type Enter = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, PointL, *mut u32) -> i32;
    type Over = unsafe extern "system" fn(*mut c_void, u32, PointL, *mut u32) -> i32;
    type Leave = unsafe extern "system" fn(*mut c_void) -> i32;
    let mut effect = OFFERED;
    // SAFETY: IDropTarget's methods, called on the window's thread as OLE
    // calls them; the data object lives from enter to drop or leave.
    let result = unsafe {
        match step {
            1 => {
                release(DRAGGED.swap(0, Ordering::AcqRel) as *mut c_void);
                let data = match data_object(&path) {
                    Ok(data) => data,
                    Err(error) => {
                        log("test-input", "ERROR", &error);
                        return;
                    }
                };
                DRAGGED.store(data as usize, Ordering::Release);
                method::<Enter>(target, 3)(target, data, MK_LBUTTON, at, &mut effect)
            }
            2 => method::<Over>(target, 4)(target, MK_LBUTTON, at, &mut effect),
            3 => {
                let data = DRAGGED.swap(0, Ordering::AcqRel) as *mut c_void;
                let dropped = method::<Enter>(target, 6)(target, data, 0, at, &mut effect);
                release(data);
                dropped
            }
            4 => {
                release(DRAGGED.swap(0, Ordering::AcqRel) as *mut c_void);
                method::<Leave>(target, 5)(target)
            }
            5 => {
                log("test-input", "INFO", &format!("the window's thread is in COM's {}", apartment()));
                let mut written = std::path::PathBuf::from(&path).into_os_string();
                written.push(".marshal");
                match marshal(target).and_then(|bytes| std::fs::write(&written, bytes).map_err(|error| error.to_string())) {
                    Ok(()) => 0,
                    Err(error) => {
                        log("test-input", "ERROR", &format!("the drop target could not be marshalled: {error}"));
                        return;
                    }
                }
            }
            _ => return,
        }
    };
    let what = ["", "enter", "over", "drop", "leave", "target marshalled"][step];
    log("test-input", "INFO", &format!("drag {what} at {}, {}: result {result:#x}, effect {effect}", point.x, point.y));
}

/// The drop target, marshalled for another process of this computer, as
/// COM hands it to a drag's source.
fn marshal(target: *mut c_void) -> Result<Vec<u8>, String> {
    use windows::Win32::System::{
        Com::{
            MSHCTX_LOCAL, MSHLFLAGS_NORMAL,
            Marshal::CoMarshalInterface,
            StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream},
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    };
    use windows::core::{GUID as Guid, IUnknown, Interface};
    const IID_DROP_TARGET: Guid = Guid::from_u128(0x00000122_0000_0000_c000_000000000046);
    // SAFETY: a stream of this function's own; the target is borrowed for
    // the call, which takes its own reference for the stream.
    unsafe {
        let stream = CreateStreamOnHGlobal(Default::default(), true).map_err(|error| error.to_string())?;
        let unknown = IUnknown::from_raw_borrowed(&target).ok_or("no target")?;
        CoMarshalInterface(&stream, &IID_DROP_TARGET, unknown, MSHCTX_LOCAL.0 as u32, None, MSHLFLAGS_NORMAL.0 as u32)
            .map_err(|error| error.to_string())?;
        let memory = GetHGlobalFromStream(&stream).map_err(|error| error.to_string())?;
        let size = GlobalSize(memory);
        let bytes = GlobalLock(memory) as *const u8;
        if bytes.is_null() {
            return Err("the stream's memory could not be read".into());
        }
        let copy = std::slice::from_raw_parts(bytes, size).to_vec();
        let _ = GlobalUnlock(memory);
        Ok(copy)
    }
}

/// Which COM apartment this thread is in, in words.
fn apartment() -> String {
    use windows_sys::Win32::System::Com::CoGetApartmentType;
    let (mut kind, mut qualifier) = (0, 0);
    // SAFETY: two out values.
    let result = unsafe { CoGetApartmentType(&mut kind, &mut qualifier) };
    if result < 0 {
        return format!("no apartment ({result:#x})");
    }
    let name = match kind {
        0 => "single-threaded apartment",
        1 => "multithreaded apartment",
        2 => "neutral apartment",
        3 => "main single-threaded apartment",
        _ => "unknown apartment",
    };
    format!("{name} (kind {kind}, qualifier {qualifier}, thread {})", unsafe {
        windows_sys::Win32::System::Threading::GetCurrentThreadId()
    })
}
