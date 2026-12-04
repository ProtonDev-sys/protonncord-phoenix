//! Runs the tests that start a Phoenix on a desktop of their own, which is
//! never shown: its windows are not on the user's screen, take no focus, and
//! are not covered by the user's windows, under which Phoenix stops drawing
//! and answering clicks. Captures and posted input work there as anywhere.

use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr::null};

/// Set to run a test on the user's own desktop, to watch it.
const VISIBLE: &str = "PROTONCORD_TEST_VISIBLE";
/// Set in the process that already runs on the hidden desktop.
const INSIDE: &str = "PROTONCORD_TEST_DESKTOP";
const DESKTOP: &str = "ProtonnCordTest";

type Handle = *mut c_void;

#[repr(C)]
struct StartupInfo {
    size: u32,
    reserved: *const u16,
    desktop: *const u16,
    title: *const u16,
    position: [u32; 7],
    flags: u32,
    show: u16,
    reserved_size: u16,
    reserved_bytes: *const u8,
    input: Handle,
    output: Handle,
    error: Handle,
}

#[repr(C)]
struct ProcessInfo {
    process: Handle,
    thread: Handle,
    process_id: u32,
    thread_id: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateDesktopW(
        name: *const u16,
        device: *const u16,
        mode: *const c_void,
        flags: u32,
        access: u32,
        security: *const c_void,
    ) -> Handle;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateProcessW(
        application: *const u16,
        command_line: *mut u16,
        process_security: *const c_void,
        thread_security: *const c_void,
        inherit: i32,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const StartupInfo,
        information: *mut ProcessInfo,
    ) -> i32;
    fn GetCommandLineW() -> *const u16;
    fn GetStdHandle(which: u32) -> Handle;
    fn CreateJobObjectW(security: *const c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: u32, information: *const c_void, size: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn ResumeThread(thread: Handle) -> u32;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
}

/// Runs this same command on the hidden desktop and returns its exit code.
/// `None` when this process is the one running there, or the user asked to
/// watch the test on their own desktop.
pub fn rerun() -> Option<Result<u8, String>> {
    if std::env::var_os(INSIDE).is_some() || std::env::var_os(VISIBLE).is_some() {
        return None;
    }
    Some(run_hidden())
}

fn run_hidden() -> Result<u8, String> {
    const GENERIC_ALL: u32 = 0x1000_0000;
    const CREATE_SUSPENDED: u32 = 0x4;
    const STARTF_USESTDHANDLES: u32 = 0x100;
    const EXTENDED_LIMITS: u32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;
    let wide = |text: &std::ffi::OsStr| text.encode_wide().chain([0]).collect::<Vec<u16>>();
    let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());

    let name = wide(DESKTOP.as_ref());
    // SAFETY: the name is NUL-terminated. The desktop lives while this
    // process, or any on it, holds it; it is never switched to.
    let desktop = unsafe { CreateDesktopW(name.as_ptr(), null(), null(), 0, GENERIC_ALL, null()) };
    if desktop.is_null() {
        return Err(failed("cannot create the test desktop"));
    }
    let exe = wide(std::env::current_exe().map_err(|error| error.to_string())?.as_os_str());
    // SAFETY: the process's own command line, NUL-terminated and never freed.
    let mut command_line: Vec<u16> = unsafe {
        let line = GetCommandLineW();
        let length = (0..).take_while(|&at| *line.add(at) != 0).count();
        std::slice::from_raw_parts(line, length + 1).to_vec()
    };
    let station = wide(format!("WinSta0\\{DESKTOP}").as_ref());
    // SAFETY: nothing else runs yet: this is the start of `main`.
    unsafe { std::env::set_var(INSIDE, "1") };
    // SAFETY: plain values; the standard handles are this process's own.
    let startup = unsafe {
        StartupInfo {
            size: size_of::<StartupInfo>() as u32,
            reserved: null(),
            desktop: station.as_ptr(),
            title: null(),
            position: [0; 7],
            flags: STARTF_USESTDHANDLES,
            show: 0,
            reserved_size: 0,
            reserved_bytes: null(),
            input: GetStdHandle(-10i32 as u32),
            output: GetStdHandle(-11i32 as u32),
            error: GetStdHandle(-12i32 as u32),
        }
    };
    let mut process = ProcessInfo {
        process: std::ptr::null_mut(),
        thread: std::ptr::null_mut(),
        process_id: 0,
        thread_id: 0,
    };
    // SAFETY: every string is NUL-terminated and outlives the call; the
    // command line is a writable copy.
    let created = unsafe {
        CreateProcessW(
            exe.as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED,
            null(),
            null(),
            &startup,
            &mut process,
        )
    };
    if created == 0 {
        return Err(failed("cannot start the test on its desktop"));
    }
    // Everything the test starts ends with this process, so no Phoenix is
    // ever left running where nobody can see it.
    let mut limits = [0u64; 18];
    limits[2] = u64::from(KILL_ON_JOB_CLOSE);
    // SAFETY: the buffer is a JOBOBJECT_EXTENDED_LIMIT_INFORMATION, whose
    // limit flags are its third 8 bytes; the handles are live.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if !job.is_null() {
            SetInformationJobObject(job, EXTENDED_LIMITS, limits.as_ptr().cast(), size_of_val(&limits) as u32);
            AssignProcessToJobObject(job, process.process);
        }
        ResumeThread(process.thread);
        WaitForSingleObject(process.process, u32::MAX);
        let mut code = 1;
        GetExitCodeProcess(process.process, &mut code);
        Ok(code.min(255) as u8)
    }
}
