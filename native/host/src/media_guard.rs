//! Prevents a broken system `msmpeg2vdec.dll` decoder from crashing Discord.
//!
//! When Windows fails to decrypt `msmpeg2vdec.dll`'s protected code segments
//! (for example returning `STATUS_INVALID_IMAGE_HASH`), any H.264 or MPEG-2
//! decode through Media Foundation faults with `0xC0000096` or `0xC000001D`.
//!
//! On startup we immediately hook `msmpeg2vdec.dll!DllGetClassObject` (if
//! mapped now, and via `LdrRegisterDllNotification` whenever it loads) and pin
//! the module so COM's `CoFreeUnusedLibraries` cannot unload it and reload an
//! unhooked copy later. In parallel, a background thread runs Discord's
//! sibling `video-codec-probe.exe --paths mf-decode` out of process. Healthy
//! systems resolve to normal pass-through forwarding. If the probe crashes
//! with a fatal exception code, `CLSID_CMSH264DecoderMFT` fails over to a
//! synchronous software OpenH264 `IMFTransform` and MPEG-2 decoder CLSIDs
//! return `CLASS_E_CLASSNOTAVAILABLE`.

mod h264_mft;

use protoncord_hook::Image;
use std::{
    ffi::c_void,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    ptr::null_mut,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::HMODULE,
        System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
            GetModuleHandleExW, GetModuleHandleW, GetProcAddress,
        },
    },
    core::{GUID, w},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_POLL: Duration = Duration::from_millis(25);
const CLASS_E_CLASSNOTAVAILABLE: i32 = 0x8004_0111_u32 as i32;
const LDR_DLL_NOTIFICATION_REASON_LOADED: u32 = 1;
const LDR_DLL_NOTIFICATION_REASON_UNLOADED: u32 = 2;

const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
const STATUS_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
const STATUS_PRIVILEGED_INSTRUCTION: u32 = 0xC000_0096;
const STATUS_HEAP_CORRUPTION: u32 = 0xC000_0374;
const STATUS_STACK_BUFFER_OVERRUN: u32 = 0xC000_0409;

/// `CLSID_CMSH264DecoderMFT`: `{62CE7E72-4C71-4D20-B15D-452831A87D9D}`.
const CLSID_MS_H264_DECODER_MFT: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
/// `CLSID_CMPEG2VideoDecoderMFT`: `{2D709E52-123F-49B5-9CBC-9AF5CDE28FB9}`.
const CLSID_MS_MPEG2_VIDEO_DECODER_MFT: GUID = GUID::from_u128(0x2d709e52_123f_49b5_9cbc_9af5cde28fb9);
/// `CLSID_CMPEG2DecoderFilter`: `{212690FB-83E5-4526-8FD7-74478B7939CD}`.
const CLSID_MS_MPEG2_DECODER_FILTER: GUID = GUID::from_u128(0x212690fb_83e5_4526_8fd7_74478b7939cd);

type DllGetClassObjectFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LdrDllLoadedNotificationData {
    flags: u32,
    full_dll_name: *const UnicodeString,
    base_dll_name: *const UnicodeString,
    dll_base: *mut c_void,
    size_of_image: u32,
}

#[repr(C)]
union LdrDllNotificationData {
    loaded: LdrDllLoadedNotificationData,
    unloaded: LdrDllLoadedNotificationData,
}

type LdrDllNotificationFn =
    unsafe extern "system" fn(reason: u32, data: *const LdrDllNotificationData, context: *mut c_void);

type LdrRegisterDllNotificationFn = unsafe extern "system" fn(
    flags: u32,
    notification_function: LdrDllNotificationFn,
    context: *mut c_void,
    cookie: *mut *mut c_void,
) -> i32;

static STARTED: AtomicBool = AtomicBool::new(false);
static HOOKED: AtomicBool = AtomicBool::new(false);
static FAILOVER_LOGGED: AtomicBool = AtomicBool::new(false);
static ORIGINAL_GET_CLASS_OBJECT: AtomicUsize = AtomicUsize::new(0);
static NOTIFICATION_COOKIE: AtomicUsize = AtomicUsize::new(0);
static PROBE_FAILED_CODE: OnceLock<Option<u32>> = OnceLock::new();

/// Arms the `msmpeg2vdec.dll` load guard immediately (so there is no race
/// with `video-mf`) and probes `video-codec-probe.exe --paths mf-decode` on a
/// background thread to decide whether to fail over or pass through.
pub(crate) fn start() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    install_guard();
    let _ = std::thread::Builder::new()
        .name("protoncord-media-guard".into())
        .spawn(|| {
            let _ = should_fail_over();
        });
}

fn should_fail_over() -> bool {
    PROBE_FAILED_CODE
        .get_or_init(|| {
            let code = probe_crashing_mf_decoder();
            if let Some(code) = code {
                crate::log(
                    "media-guard",
                    "WARN",
                    &format!(
                        "msmpeg2vdec.dll crashed out-of-process ({code:#010X}); failing over H.264 decoding to OpenH264 and blocking MPEG-2 decoders"
                    ),
                );
            }
            code
        })
        .is_some()
}

fn is_crash_status(code: u32) -> bool {
    matches!(
        code,
        STATUS_ACCESS_VIOLATION
            | STATUS_ILLEGAL_INSTRUCTION
            | STATUS_PRIVILEGED_INSTRUCTION
            | STATUS_HEAP_CORRUPTION
            | STATUS_STACK_BUFFER_OVERRUN
    )
}

fn same_guid(left: &GUID, right: &GUID) -> bool {
    left.data1 == right.data1
        && left.data2 == right.data2
        && left.data3 == right.data3
        && left.data4 == right.data4
}

fn is_blocked_clsid(clsid: &GUID) -> bool {
    same_guid(clsid, &CLSID_MS_H264_DECODER_MFT)
        || same_guid(clsid, &CLSID_MS_MPEG2_VIDEO_DECODER_MFT)
        || same_guid(clsid, &CLSID_MS_MPEG2_DECODER_FILTER)
}

fn probe_exe_beside(executable: &Path) -> Option<std::path::PathBuf> {
    let candidate = executable.parent()?.join("video-codec-probe.exe");
    candidate.is_file().then_some(candidate)
}

fn probe_crashing_mf_decoder() -> Option<u32> {
    let executable = std::env::current_exe().ok()?;
    let probe = probe_exe_beside(&executable)?;
    let mut child = Command::new(probe)
        .args(["--paths", "mf-decode"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code()? as u32;
                return is_crash_status(code).then_some(code);
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(PROBE_POLL),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Err(_) => return None,
        }
    }
}

fn install_guard() {
    register_dll_notification();
    // SAFETY: queries whether `msmpeg2vdec.dll` is already mapped in this process.
    let module = unsafe { GetModuleHandleW(w!("msmpeg2vdec.dll")) };
    if !module.is_null() {
        hook_msmpeg2vdec(module);
    }
}

fn register_dll_notification() {
    // SAFETY: resolves the standard `LdrRegisterDllNotification` export from `ntdll.dll`.
    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll"));
        if ntdll.is_null() {
            return;
        }
        let Some(addr) = GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) else {
            return;
        };
        let register: LdrRegisterDllNotificationFn = std::mem::transmute(addr);
        let mut cookie = null_mut();
        if register(0, on_dll_notification, null_mut(), &mut cookie) >= 0 {
            NOTIFICATION_COOKIE.store(cookie as usize, Ordering::Release);
        }
    }
}

fn is_msmpeg2vdec_name(name: &UnicodeString) -> bool {
    if name.buffer.is_null() || name.length == 0 || !name.length.is_multiple_of(2) {
        return false;
    }
    // SAFETY: Windows supplies a valid UTF-16 slice of `length` bytes for the DLL base name.
    let units = unsafe { std::slice::from_raw_parts(name.buffer, name.length as usize / 2) };
    let text = String::from_utf16_lossy(units);
    text.eq_ignore_ascii_case("msmpeg2vdec.dll")
}

unsafe extern "system" fn on_dll_notification(
    reason: u32,
    data: *const LdrDllNotificationData,
    _context: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    match reason {
        LDR_DLL_NOTIFICATION_REASON_LOADED => {
            // SAFETY: `reason == LOADED` guarantees the `loaded` union variant is active.
            let loaded = unsafe { &(*data).loaded };
            if !loaded.base_dll_name.is_null()
                && !loaded.dll_base.is_null()
                && is_msmpeg2vdec_name(unsafe { &*loaded.base_dll_name })
            {
                hook_msmpeg2vdec(loaded.dll_base as HMODULE);
            }
        }
        LDR_DLL_NOTIFICATION_REASON_UNLOADED => {
            // SAFETY: `reason == UNLOADED` guarantees the `unloaded` union variant is active.
            let unloaded = unsafe { &(*data).unloaded };
            if !unloaded.base_dll_name.is_null()
                && is_msmpeg2vdec_name(unsafe { &*unloaded.base_dll_name })
            {
                // If pinning was ever unavailable and the DLL unloaded anyway,
                // re-arm the hook for its next load.
                ORIGINAL_GET_CLASS_OBJECT.store(0, Ordering::Release);
                HOOKED.store(false, Ordering::Release);
            }
        }
        _ => {}
    }
}

fn pin_module(address: usize) {
    let mut pinned: HMODULE = null_mut();
    // SAFETY: pins the already-mapped `msmpeg2vdec.dll` so COM's
    // `CoFreeUnusedLibraries` cannot unload it and reload an unhooked copy.
    unsafe {
        let _ = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            address as *const u16,
            &mut pinned,
        );
    }
}

fn hook_msmpeg2vdec(module: HMODULE) {
    if HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: `module` is a live mapped `msmpeg2vdec.dll` base address.
    let result = unsafe {
        let Some(export) = GetProcAddress(module, c"DllGetClassObject".as_ptr().cast()) else {
            HOOKED.store(false, Ordering::Release);
            return;
        };
        let export_addr = export as usize;
        pin_module(export_addr);
        let image = match Image::at(module as usize) {
            Ok(image) => image,
            Err(error) => {
                HOOKED.store(false, Ordering::Release);
                crate::log(
                    "media-guard",
                    "WARN",
                    &format!("could not inspect msmpeg2vdec.dll: {error}"),
                );
                return;
            }
        };
        let original = protoncord_hook::hook(
            &image,
            export_addr,
            dll_get_class_object_detour as *const () as usize,
        );
        match original {
            Ok(trampoline) => {
                ORIGINAL_GET_CLASS_OBJECT.store(trampoline, Ordering::Release);
                Ok(())
            }
            Err(error) => {
                HOOKED.store(false, Ordering::Release);
                Err(error)
            }
        }
    };
    match result {
        Ok(()) => crate::log(
            "media-guard",
            "INFO",
            "hooked msmpeg2vdec.dll!DllGetClassObject (module pinned)",
        ),
        Err(error) => crate::log(
            "media-guard",
            "WARN",
            &format!("could not hook msmpeg2vdec.dll!DllGetClassObject: {error}"),
        ),
    }
}

unsafe extern "system" fn dll_get_class_object_detour(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    // SAFETY: `rclsid` is a valid COM CLSID pointer when non-null.
    if !rclsid.is_null() {
        let clsid = unsafe { &*rclsid };
        if is_blocked_clsid(clsid) && should_fail_over() {
            if same_guid(clsid, &CLSID_MS_H264_DECODER_MFT) {
                if !FAILOVER_LOGGED.swap(true, Ordering::AcqRel) {
                    crate::log(
                        "media-guard",
                        "INFO",
                        "serving OpenH264 H.264 decoder failover",
                    );
                }
                return h264_mft::create_class_factory(riid, ppv);
            }
            if !ppv.is_null() {
                // SAFETY: caller provides a writable output slot when non-null.
                unsafe { *ppv = null_mut() };
            }
            return CLASS_E_CLASSNOTAVAILABLE;
        }
    }
    let trampoline = ORIGINAL_GET_CLASS_OBJECT.load(Ordering::Acquire);
    if trampoline == 0 {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    // SAFETY: `trampoline` is the original `DllGetClassObject` entry created by `protoncord_hook::hook`.
    let original: DllGetClassObjectFn = unsafe { std::mem::transmute(trampoline) };
    unsafe { original(rclsid, riid, ppv) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_fatal_decoder_exit_codes() {
        assert!(is_crash_status(STATUS_PRIVILEGED_INSTRUCTION));
        assert!(is_crash_status(STATUS_ILLEGAL_INSTRUCTION));
        assert!(is_crash_status(STATUS_ACCESS_VIOLATION));
        assert!(is_crash_status(STATUS_STACK_BUFFER_OVERRUN));
        assert!(is_crash_status(STATUS_HEAP_CORRUPTION));
        assert!(!is_crash_status(0));
        assert!(!is_crash_status(1));
    }

    #[test]
    fn blocks_only_msmpeg2vdec_decoder_clsids() {
        assert!(is_blocked_clsid(&CLSID_MS_H264_DECODER_MFT));
        assert!(is_blocked_clsid(&CLSID_MS_MPEG2_VIDEO_DECODER_MFT));
        assert!(is_blocked_clsid(&CLSID_MS_MPEG2_DECODER_FILTER));
        let remux = GUID::from_u128(0x05a47ebb_8bf0_4cbf_ad2f_3b71d75866f5);
        assert!(!is_blocked_clsid(&remux));
    }

    #[test]
    fn matches_msmpeg2vdec_name_case_insensitively() {
        let upper: Vec<u16> = "MSMPEG2VDEC.DLL".encode_utf16().collect();
        let entry = UnicodeString {
            length: (upper.len() * 2) as u16,
            maximum_length: (upper.len() * 2) as u16,
            buffer: upper.as_ptr(),
        };
        assert!(is_msmpeg2vdec_name(&entry));

        let other: Vec<u16> = "mfplat.dll".encode_utf16().collect();
        let entry = UnicodeString {
            length: (other.len() * 2) as u16,
            maximum_length: (other.len() * 2) as u16,
            buffer: other.as_ptr(),
        };
        assert!(!is_msmpeg2vdec_name(&entry));
    }

    #[test]
    fn hooks_real_msmpeg2vdec_and_fails_over_h264_when_probed_broken() {
        use windows_sys::Win32::{
            Foundation::FreeLibrary, System::LibraryLoader::LoadLibraryW,
        };
        // `IID_IClassFactory`: `{00000001-0000-0000-C000-000000000046}`.
        const IID_CLASS_FACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);
        // `CLSID_MPEG2TSToMP4` remuxer inside `msmpeg2vdec.dll`.
        const CLSID_REMUX: GUID = GUID::from_u128(0x05a47ebb_8bf0_4cbf_ad2f_3b71d75866f5);
        // Simulate a crashed probe so this test is deterministic on any machine.
        let _ = PROBE_FAILED_CODE.set(Some(STATUS_PRIVILEGED_INSTRUCTION));
        // SAFETY: loads the system DLL and calls its exported `DllGetClassObject` after hooking.
        unsafe {
            let module = LoadLibraryW(w!("msmpeg2vdec.dll"));
            assert!(!module.is_null(), "msmpeg2vdec.dll should load");
            hook_msmpeg2vdec(module);
            assert!(HOOKED.load(Ordering::Acquire));

            // Attempting to free the pinned module must keep it mapped and hooked.
            FreeLibrary(module);
            let still_loaded = GetModuleHandleW(w!("msmpeg2vdec.dll"));
            assert_eq!(still_loaded, module);

            let export = GetProcAddress(module, c"DllGetClassObject".as_ptr().cast())
                .expect("DllGetClassObject export");
            let get_class_object: DllGetClassObjectFn = std::mem::transmute(export);

            let mut factory = null_mut();
            let h264_hr =
                get_class_object(&CLSID_MS_H264_DECODER_MFT, &IID_CLASS_FACTORY, &mut factory);
            assert_eq!(h264_hr, 0);
            assert!(!factory.is_null());
            let vtbl = *(factory as *const *const *const c_void);
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtbl.add(2));
            release(factory);

            let mut mpeg2_factory = null_mut();
            let blocked_hr = get_class_object(
                &CLSID_MS_MPEG2_VIDEO_DECODER_MFT,
                &IID_CLASS_FACTORY,
                &mut mpeg2_factory,
            );
            assert_eq!(blocked_hr, CLASS_E_CLASSNOTAVAILABLE);
            assert!(mpeg2_factory.is_null());

            let mut remux_factory = null_mut();
            let remux_hr = get_class_object(&CLSID_REMUX, &IID_CLASS_FACTORY, &mut remux_factory);
            assert_ne!(remux_hr, CLASS_E_CLASSNOTAVAILABLE);
        }
    }
}
