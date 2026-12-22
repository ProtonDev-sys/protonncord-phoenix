use std::{
    ffi::OsStr,
    io,
    mem::{size_of, zeroed},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_BAD_LENGTH, ERROR_INSUFFICIENT_BUFFER, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_FAILED,
    },
    System::{
        Diagnostics::{
            Debug::{DebugActiveProcessStop, WriteProcessMemory},
            ToolHelp::{
                CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW,
                PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPMODULE,
                TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
            },
        },
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx},
        Threading::{
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DEBUG_ONLY_THIS_PROCESS,
            GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW, QueueUserAPC,
            ResumeThread, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
        },
    },
};

const SYNCHRONIZE: u32 = 0x0010_0000;

/// A suspended child process ready to run as soon as [`resume`](Self::resume)
/// is called: its image is mapped, the host DLL load APC is queued on its
/// primary thread, and any IFEO debug session is already detached.
pub struct SuspendedProcess {
    process: Option<Process>,
    thread: HANDLE,
}

impl SuspendedProcess {
    pub fn resume(mut self) -> io::Result<Process> {
        let process = self.process.take().expect("suspended process live");
        let thread = std::mem::replace(&mut self.thread, null_mut());
        // SAFETY: `thread` came from CreateProcessW and is closed right after.
        let resumed = unsafe { ResumeThread(thread) };
        let error = io::Error::last_os_error();
        unsafe { CloseHandle(thread) };
        if resumed == u32::MAX {
            // SAFETY: child never ran Phoenix code; terminate it on failure.
            unsafe { TerminateProcess(process.handle, 1) };
            Err(error)
        } else {
            Ok(process)
        }
    }
}

impl Drop for SuspendedProcess {
    fn drop(&mut self) {
        if let Some(process) = self.process.take() {
            // SAFETY: child was never resumed; terminate it cleanly.
            unsafe { TerminateProcess(process.handle, 1) };
        }
        if !self.thread.is_null() {
            // SAFETY: owned thread handle from CreateProcessW.
            unsafe { CloseHandle(self.thread) };
            self.thread = null_mut();
        }
    }
}

/// An open wait handle to a specific process verified to be running `expected`.
pub struct ParentWait {
    handle: HANDLE,
}

impl ParentWait {
    /// Opens `pid` for synchronization only if its image path matches `expected`.
    /// Returns `None` if `pid` has already exited or belongs to another program.
    pub fn open_matching(pid: u32, expected: &Path) -> Option<Self> {
        let expected = expected.canonicalize().ok()?;
        // SAFETY: limited query + synchronize access on a specific PID.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return None;
        }
        match query_image_path(handle) {
            Ok(actual) if same_image_path(&actual, &expected) => Some(Self { handle }),
            _ => {
                // SAFETY: handle opened above and not kept.
                unsafe { CloseHandle(handle) };
                None
            }
        }
    }

    /// Wait for a graceful shutdown without leaving a helper behind forever.
    pub fn exited_within(&self, timeout: std::time::Duration) -> bool {
        // SAFETY: this object owns a valid synchronization handle.
        unsafe { WaitForSingleObject(self.handle, timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32) == 0 }
    }
}

impl Drop for ParentWait {
    fn drop(&mut self) {
        // SAFETY: `handle` came from `OpenProcess` and is closed once.
        unsafe { CloseHandle(self.handle) };
    }
}

pub struct Process {
    handle: HANDLE,
    id: u32,
}

impl Process {
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn wait(&self) -> io::Result<u32> {
        let mut code = 0;
        // SAFETY: `handle` is an open process handle owned by `self`.
        unsafe {
            if WaitForSingleObject(self.handle, INFINITE) == WAIT_FAILED
                || GetExitCodeProcess(self.handle, &mut code) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(code)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateProcessW and is closed once.
        unsafe { CloseHandle(self.handle) };
    }
}

pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// Quotes one argument for `CommandLineToArgvW` and the MSVC runtime.
fn quote(arg: &str, out: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
}

pub(crate) fn command_line(exe: &Path, arguments: &[String]) -> String {
    let mut line = String::new();
    quote(&exe.to_string_lossy(), &mut line);
    for arg in arguments {
        line.push(' ');
        quote(arg, &mut line);
    }
    line
}

pub(crate) fn query_image_path(process: HANDLE) -> io::Result<PathBuf> {
    let mut stack = [0u16; 1024];
    let mut length = stack.len() as u32;
    // SAFETY: `process` is a valid query handle and `stack` is writable.
    if unsafe { QueryFullProcessImageNameW(process, 0, stack.as_mut_ptr(), &mut length) } != 0 {
        return Ok(PathBuf::from(String::from_utf16_lossy(&stack[..length as usize])));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
        return Err(error);
    }
    let mut heap = vec![0u16; 32_768];
    let mut length = heap.len() as u32;
    // SAFETY: `process` is valid and `heap` is writable for `length` units.
    if unsafe { QueryFullProcessImageNameW(process, 0, heap.as_mut_ptr(), &mut length) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&heap[..length as usize])))
}

/// Whether `pid` is currently running `exe`, without enumerating all processes.
pub fn matches_image(pid: u32, exe: &Path) -> io::Result<bool> {
    let expected = exe.canonicalize()?;
    // SAFETY: query-only access on a specific PID.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Ok(false);
    }
    let result = query_image_path(process);
    // SAFETY: handle opened above.
    unsafe { CloseHandle(process) };
    Ok(result.is_ok_and(|actual| same_image_path(&actual, &expected)))
}

/// Returns a running process whose image path is `exe`, if one exists.
/// Every running process whose image is `exe`.
pub fn find_running(exe: &Path) -> io::Result<Vec<u32>> {
    let expected = exe.canonicalize()?;
    // SAFETY: snapshot handle is closed below on every path.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let result = find_in_snapshot(snapshot, &expected);
    // SAFETY: snapshot is a live owned handle.
    unsafe { CloseHandle(snapshot) };
    result
}

/// The running processes that process `parent` started.
pub(crate) fn started_by(parent: u32) -> io::Result<Vec<u32>> {
    // SAFETY: the snapshot is checked, read into an entry of the size it
    // says and closed below.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut started = Vec::new();
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            if entry.th32ParentProcessID == parent {
                started.push(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        Ok(started)
    }
}

fn find_in_snapshot(snapshot: HANDLE, expected: &Path) -> io::Result<Vec<u32>> {
    let mut found = Vec::new();
    // SAFETY: PROCESSENTRY32W is a plain old data structure.
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: entry has the required size and snapshot is valid.
    if unsafe { Process32FirstW(snapshot, &mut entry) } == 0 {
        return Ok(found);
    }
    loop {
        let end = entry
            .szExeFile
            .iter()
            .position(|character| *character == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if expected
            .file_name()
            .is_some_and(|expected| name.eq_ignore_ascii_case(&expected.to_string_lossy()))
        {
            // SAFETY: query-only access is requested for the enumerated PID.
            let process =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
            if !process.is_null() {
                let queried = query_image_path(process);
                // SAFETY: process is an owned query handle.
                unsafe { CloseHandle(process) };
                if let Ok(actual) = queried
                    && same_image_path(&actual, expected)
                {
                    found.push(entry.th32ProcessID);
                }
            }
        }
        // SAFETY: entry retains its declared size and snapshot is valid.
        if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
            return Ok(found);
        }
    }
}

/// Ends process `pid` and waits until it is gone.
pub fn stop(pid: u32) -> io::Result<()> {
    // SAFETY: the handle is checked, used for this process alone and closed.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ended = TerminateProcess(process, 0) != 0 && WaitForSingleObject(process, 15_000) == 0;
        let error = io::Error::last_os_error();
        CloseHandle(process);
        if ended { Ok(()) } else { Err(error) }
    }
}

/// Whether process `pid` has loaded a module named `name`.
pub fn has_module(pid: u32, name: &str) -> bool {
    // Windows refuses module snapshots with ERROR_BAD_LENGTH while the
    // process is still loading modules, so retry briefly.
    let mut snapshot = INVALID_HANDLE_VALUE;
    for _ in 0..10 {
        // SAFETY: the snapshot handle is closed below on every path.
        snapshot =
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
        if snapshot != INVALID_HANDLE_VALUE
            || io::Error::last_os_error().raw_os_error() != Some(ERROR_BAD_LENGTH as i32)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: MODULEENTRY32W is a plain old data structure.
    let mut entry: MODULEENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
    let mut found = false;
    // SAFETY: entry has the required size and snapshot is valid.
    let mut more = unsafe { Module32FirstW(snapshot, &mut entry) } != 0;
    while more && !found {
        let end = entry
            .szModule
            .iter()
            .position(|character| *character == 0)
            .unwrap_or(entry.szModule.len());
        found = String::from_utf16_lossy(&entry.szModule[..end]).eq_ignore_ascii_case(name);
        // SAFETY: as above.
        more = unsafe { Module32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: snapshot is a live owned handle.
    unsafe { CloseHandle(snapshot) };
    found
}

pub(crate) fn same_image_path(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        let text = path.to_string_lossy();
        text.strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .replace('/', "\\")
    }
    normalized(left).eq_ignore_ascii_case(&normalized(right))
}

/// Starts `exe` suspended, queues the runtime load on its main thread and
/// resumes it. The child is terminated if any step fails.
pub fn launch(
    exe: &Path,
    arguments: &[String],
    host: &Path,
    skip_ifeo_debugger: bool,
) -> io::Result<Process> {
    prepare_suspended(exe, arguments, host, skip_ifeo_debugger)?.resume()
}

/// Starts `exe` suspended with `arguments`, queues `host` on its main thread,
/// and detaches any IFEO debug session so it can be resumed immediately once
/// an exiting parent finishes shutting down.
pub fn prepare_suspended(
    exe: &Path,
    arguments: &[String],
    host: &Path,
    skip_ifeo_debugger: bool,
) -> io::Result<SuspendedProcess> {
    prepare_suspended_line(exe, command_line(exe, arguments), host, skip_ifeo_debugger)
}

/// Launches `exe` without injecting any host DLL, skipping any IFEO debugger
/// entry via `DEBUG_ONLY_THIS_PROCESS` when `skip_ifeo_debugger` is set and
/// preserving inherited handles (needed for Chromium/CEF `--type=...` helpers).
pub fn launch_plain(
    exe: &Path,
    arguments: &[String],
    skip_ifeo_debugger: bool,
) -> io::Result<Process> {
    let line = command_line(exe, arguments);
    let application = wide(exe);
    let mut line = wide(line);
    let directory = exe
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(wide);
    let mut startup: STARTUPINFOW = unsafe { zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    let mut info: PROCESS_INFORMATION = unsafe { zeroed() };
    let flags = CREATE_SUSPENDED
        | CREATE_UNICODE_ENVIRONMENT
        | if skip_ifeo_debugger {
            DEBUG_ONLY_THIS_PROCESS
        } else {
            0
        };
    // SAFETY: pointers are live null-terminated wide strings; `bInheritHandles = 1`
    // preserves pipes/IPC handles passed by Phoenix to its subprocesses.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            flags,
            null(),
            directory.as_ref().map_or(null(), |dir| dir.as_ptr()),
            &startup,
            &mut info,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }
    let suspended = SuspendedProcess {
        process: Some(Process {
            handle: info.hProcess,
            id: info.dwProcessId,
        }),
        thread: info.hThread,
    };
    if skip_ifeo_debugger {
        let actual = query_image_path(info.hProcess)?;
        if !same_image_path(&actual, exe) {
            return Err(io::Error::other(format!(
                "IFEO redirected Phoenix to {}; stopped the suspended child",
                actual.display()
            )));
        }
        // SAFETY: created with DEBUG_ONLY_THIS_PROCESS above.
        if unsafe { DebugActiveProcessStop(info.dwProcessId) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    suspended.resume()
}

fn prepare_suspended_line(
    exe: &Path,
    line: String,
    host: &Path,
    skip_ifeo_debugger: bool,
) -> io::Result<SuspendedProcess> {
    let application = wide(exe);
    let mut line = wide(line);
    // A bare file name has an empty parent, which CreateProcessW rejects.
    let directory = exe
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(wide);
    let mut startup: STARTUPINFOW = unsafe { zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    let mut info: PROCESS_INFORMATION = unsafe { zeroed() };

    // SAFETY: every pointer is a live, null-terminated wide string or a
    // zeroed out-structure, and the environment is inherited.
    // DEBUG_ONLY_THIS_PROCESS tells Windows that this process is the debugger
    // for the child. Windows consequently skips the child's IFEO Debugger
    // value instead of recursively starting this router again. The child is
    // detached before its primary thread is resumed.
    let flags = CREATE_SUSPENDED
        | CREATE_UNICODE_ENVIRONMENT
        | if skip_ifeo_debugger {
            DEBUG_ONLY_THIS_PROCESS
        } else {
            0
        };
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            null(),
            directory.as_ref().map_or(null(), |dir| dir.as_ptr()),
            &startup,
            &mut info,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }

    let suspended = SuspendedProcess {
        process: Some(Process {
            handle: info.hProcess,
            id: info.dwProcessId,
        }),
        thread: info.hThread,
    };
    // The runtime loads before Phoenix's entry point and makes its built-in
    // changes from inside the process, so the launcher never reads the
    // executable.
    if skip_ifeo_debugger {
        let actual = query_image_path(info.hProcess)?;
        if !same_image_path(&actual, exe) {
            return Err(io::Error::other(format!(
                "IFEO redirected Phoenix to {}; stopped the suspended child",
                actual.display()
            )));
        }
    }
    queue_load(&info, &wide(host))?;
    if skip_ifeo_debugger {
        // SAFETY: this process created the child with
        // DEBUG_ONLY_THIS_PROCESS and remains its debugger here.
        if unsafe { DebugActiveProcessStop(info.dwProcessId) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(suspended)
}

/// Copies `dll` into the child and queues `LoadLibraryW(dll)` on its main
/// thread. Kernel32 maps at the same base in every process of a session.
fn queue_load(info: &PROCESS_INFORMATION, dll: &[u16]) -> io::Result<()> {
    queue_load_in(info.hProcess, info.hThread, dll)
}

pub(crate) fn queue_load_in(process: HANDLE, thread: HANDLE, dll: &[u16]) -> io::Result<()> {
    let bytes = std::mem::size_of_val(dll);
    // SAFETY: the process handle has full access; the allocation is sized
    // for the path and never freed because the loader may read it at any time
    // before the APC returns.
    unsafe {
        let remote = VirtualAllocEx(
            process,
            null(),
            bytes,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if remote.is_null() {
            return Err(io::Error::last_os_error());
        }
        if WriteProcessMemory(
            process,
            remote,
            dll.as_ptr().cast(),
            bytes,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        const KERNEL32: &[u16] = &[
            b'k' as u16, b'e' as u16, b'r' as u16, b'n' as u16, b'e' as u16, b'l' as u16,
            b'3' as u16, b'2' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
        ];
        let kernel32 = GetModuleHandleW(KERNEL32.as_ptr());
        let load = GetProcAddress(kernel32, c"LoadLibraryW".as_ptr().cast())
            .ok_or_else(io::Error::last_os_error)?;
        // SAFETY: LoadLibraryW takes one pointer-sized argument, as a PAPCFUNC does.
        let routine = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "system" fn(usize),
        >(load);
        if QueueUserAPC(Some(routine), thread, remote as usize) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_like_the_msvc_runtime() {
        let mut out = String::new();
        quote(r#"a "b" c\"#, &mut out);
        assert_eq!(out, r#""a \"b\" c\\""#);
        let line = command_line(
            Path::new(r"C:\Program Files\D.exe"),
            &["--multi-instance".into(), String::new()],
        );
        assert_eq!(line, r#""C:\Program Files\D.exe" --multi-instance """#);
    }

    #[test]
    fn image_paths_ignore_extended_prefix_and_case() {
        assert!(same_image_path(
            Path::new(r"C:\Apps\Discord.exe"),
            Path::new(r"\\?\c:\apps\DISCORD.EXE"),
        ));
    }
}
