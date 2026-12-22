//! Following Discord's launcher to the Phoenix it starts.
//!
//! Discord's own install keeps one launcher, `<root>\Discord.exe`, which is
//! updated in place, and starts the Phoenix build `install-state` names from
//! a folder of its own, `<root>\phoenix-<version>`. A route on the launcher
//! holds across Discord's updates; a route on Phoenix's path would not.
//!
//! The launcher runs as this process's debuggee, which makes every process
//! it starts a debuggee too, reported before any of its code has run.
//! Phoenix is held there, has the runtime queued on its first thread as
//! `inject` does for a Phoenix it starts itself, and is let go; anything
//! else is let go at once. Nothing is followed after Phoenix is found.
//!
//! The launcher ends as soon as it has started Phoenix, and Windows reports
//! a process only once its first thread runs. On a busy PC that is after the
//! launcher's end, so what the launcher started is looked up as it ends, and
//! waited for.

use crate::inject;
use std::{
    io,
    mem::{size_of, zeroed},
    path::Path,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
    Win32::{
        Foundation::{
            CloseHandle, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED, DUPLICATE_SAME_ACCESS,
            DuplicateHandle, EXCEPTION_BREAKPOINT, HANDLE, LocalFree, NTSTATUS, UNICODE_STRING,
        },
        System::{
            Diagnostics::Debug::{
                CREATE_PROCESS_DEBUG_EVENT, CREATE_PROCESS_DEBUG_INFO, ContinueDebugEvent,
                DEBUG_EVENT, DebugActiveProcessStop, DebugSetProcessKillOnExit,
                EXCEPTION_DEBUG_EVENT, EXIT_PROCESS_DEBUG_EVENT, LOAD_DLL_DEBUG_EVENT,
                WaitForDebugEvent,
            },
            Threading::{
                CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DEBUG_PROCESS, GetCurrentProcess,
                PROCESS_INFORMATION, ResumeThread, STARTUPINFOW, SuspendThread,
            },
        },
        UI::Shell::CommandLineToArgvW,
    },
};

/// The loader's breakpoint in a 32-bit process on 64-bit Windows.
const STATUS_WX86_BREAKPOINT: NTSTATUS = 0x4000_001F;
const STATUS_INFO_LENGTH_MISMATCH: NTSTATUS = 0xC000_0004_u32 as NTSTATUS;

/// How long a process started before the launcher ended is waited for.
const LATE: Duration = Duration::from_secs(60);

/// What becomes of a process the launcher starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Child {
    /// Phoenix: the runtime is queued in it, and it is let go.
    Load,
    /// Part of Discord's own start, such as an updater beside the launcher:
    /// what it starts is looked at too.
    Follow,
    /// Anything else: let go at once.
    Leave,
}

/// What a followed start came to.
pub struct Followed {
    /// The launcher's exit code, when it ended while it was followed.
    pub exit_code: Option<u32>,
    /// The process the runtime was queued in.
    pub loaded: Option<u32>,
}

/// Starts `launcher` with `arguments` and follows what it starts, for at
/// most `longest`, until `classify` names a process to load `host` in.
pub fn follow(
    launcher: &Path,
    arguments: &[String],
    host: &Path,
    classify: impl Fn(&Path, &[String]) -> Child,
    longest: Duration,
) -> io::Result<Followed> {
    let application = inject::wide(launcher);
    let mut line = inject::wide(inject::command_line(launcher, arguments));
    let directory = launcher
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(inject::wide);
    // SAFETY: plain old data, filled in below and by CreateProcessW.
    let mut startup: STARTUPINFOW = unsafe { zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    let mut info: PROCESS_INFORMATION = unsafe { zeroed() };
    // SAFETY: every pointer is a live, NUL-terminated wide string or a
    // zeroed out-structure. DEBUG_PROCESS makes this thread the debugger of
    // the launcher and of what it starts, and Windows skips the launcher's
    // own route for a process started that way.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            DEBUG_PROCESS | CREATE_UNICODE_ENVIRONMENT,
            null(),
            directory.as_ref().map_or(null(), |dir| dir.as_ptr()),
            &startup,
            &mut info,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: plain calls; the handles came from CreateProcessW. Should this
    // process end while it debugs, what it debugs carries on.
    unsafe {
        DebugSetProcessKillOnExit(0);
        CloseHandle(info.hThread);
    }
    let launcher_process = Owned(info.hProcess);
    let mut session = Session {
        launcher: info.dwProcessId,
        host: inject::wide(host),
        attached: vec![info.dwProcessId],
        reported: vec![info.dwProcessId],
        late: Vec::new(),
        broken: Vec::new(),
        followed: Followed { exit_code: None, loaded: None },
        failure: None,
    };
    let mut deadline = Instant::now() + longest;
    while session.followed.loaded.is_none() && session.failure.is_none() {
        if session.attached.is_empty() {
            if session.late.is_empty() {
                break;
            }
            deadline = deadline.min(Instant::now() + LATE);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let millis = u32::try_from(left.as_millis()).unwrap_or(u32::MAX - 1).max(1);
        // SAFETY: plain old data the call fills in.
        let mut event: DEBUG_EVENT = unsafe { zeroed() };
        // SAFETY: this thread is the debugger; `event` is writable.
        if unsafe { WaitForDebugEvent(&mut event, millis) } == 0 {
            break;
        }
        session.handle(&event, &classify);
    }
    // Whatever is still followed is let go. Windows completes any event it
    // had not reported yet as though no debugger had been there.
    for &pid in &session.attached {
        // SAFETY: this thread debugs `pid`.
        unsafe { DebugActiveProcessStop(pid) };
    }
    drop(launcher_process);
    match session.failure {
        Some(error) => Err(error),
        None => Ok(session.followed),
    }
}

struct Session {
    launcher: u32,
    host: Vec<u16>,
    /// Processes still debugged here.
    attached: Vec<u32>,
    /// Every process Windows has reported.
    reported: Vec<u32>,
    /// Those started by one that has ended, and not reported yet.
    late: Vec<u32>,
    /// Processes past the loader's breakpoint (and, for 32-bit ones, past
    /// WoW64's), by code.
    broken: Vec<(u32, NTSTATUS)>,
    followed: Followed,
    failure: Option<io::Error>,
}

impl Session {
    fn handle(&mut self, event: &DEBUG_EVENT, classify: &impl Fn(&Path, &[String]) -> Child) {
        let (pid, tid) = (event.dwProcessId, event.dwThreadId);
        let mut status = DBG_CONTINUE;
        // SAFETY: each arm reads the union member its event code names.
        match event.dwDebugEventCode {
            CREATE_PROCESS_DEBUG_EVENT => {
                let created = unsafe { event.u.CreateProcessInfo };
                close(created.hFile);
                self.reported.push(pid);
                self.late.retain(|&id| id != pid);
                if pid != self.launcher {
                    return self.child(&created, pid, tid, classify);
                }
            }
            EXIT_PROCESS_DEBUG_EVENT => {
                self.attached.retain(|&id| id != pid);
                // It is still there until this event is continued, so no
                // other process has its number, and it starts nothing more.
                let started = inject::started_by(pid).unwrap_or_default();
                self.late.extend(started.into_iter().filter(|id| !self.reported.contains(id)));
                if pid == self.launcher {
                    self.followed.exit_code = Some(unsafe { event.u.ExitProcess.dwExitCode });
                }
            }
            LOAD_DLL_DEBUG_EVENT => close(unsafe { event.u.LoadDll.hFile }),
            EXCEPTION_DEBUG_EVENT => {
                let code = unsafe { event.u.Exception.ExceptionRecord.ExceptionCode };
                // A process started under a debugger stops once at the
                // loader's breakpoint, for the debugger. Every other
                // exception is the process's own to handle.
                let loader = matches!(code, EXCEPTION_BREAKPOINT | STATUS_WX86_BREAKPOINT)
                    && !self.broken.contains(&(pid, code));
                if loader {
                    self.broken.push((pid, code));
                } else {
                    status = DBG_EXCEPTION_NOT_HANDLED;
                }
            }
            _ => {}
        }
        // SAFETY: continues the event just reported.
        unsafe { ContinueDebugEvent(pid, tid, status) };
    }

    /// A process the launcher (or something followed) started, reported
    /// before its first thread has run any of its code.
    fn child(
        &mut self,
        created: &CREATE_PROCESS_DEBUG_INFO,
        pid: u32,
        tid: u32,
        classify: &impl Fn(&Path, &[String]) -> Child,
    ) {
        // Windows closes the event's own handles when the process is let
        // go, so copies are kept for after.
        let process = duplicate(created.hProcess);
        let thread = duplicate(created.hThread);
        let mut what = match &process {
            Some(process) => inject::query_image_path(process.0)
                .map(|image| classify(&image, &arguments_of(process.0).unwrap_or_default()))
                .unwrap_or(Child::Leave),
            None => Child::Leave,
        };
        if what == Child::Load && self.followed.loaded.is_some() {
            what = Child::Leave;
        }
        if what == Child::Follow {
            self.attached.push(pid);
            // SAFETY: continues the event just reported.
            unsafe { ContinueDebugEvent(pid, tid, DBG_CONTINUE) };
            return;
        }
        // Held while it is let go, so that none of its code runs while it
        // is still debugged here.
        let held = thread
            .as_ref()
            .is_some_and(|thread| unsafe { SuspendThread(thread.0) } != u32::MAX);
        if what == Child::Load {
            let queued = match (&process, &thread) {
                (Some(process), Some(thread)) => inject::queue_load_in(process.0, thread.0, &self.host),
                _ => Err(io::Error::other("could not keep hold of Phoenix as it started")),
            };
            match queued {
                Ok(()) => self.followed.loaded = Some(pid),
                Err(error) => self.failure = Some(error),
            }
        }
        // SAFETY: continues the event just reported, then stops debugging
        // the process it came from; its thread is held, so nothing of it is
        // reported in between.
        unsafe {
            ContinueDebugEvent(pid, tid, DBG_CONTINUE);
            DebugActiveProcessStop(pid);
        }
        if held && let Some(thread) = &thread {
            // SAFETY: undoes the SuspendThread above.
            unsafe { ResumeThread(thread.0) };
        }
    }
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        close(self.0);
    }
}

fn close(handle: HANDLE) {
    if !handle.is_null() {
        // SAFETY: an open handle owned by the caller, closed once.
        unsafe { CloseHandle(handle) };
    }
}

fn duplicate(handle: HANDLE) -> Option<Owned> {
    let mut copy = null_mut();
    // SAFETY: duplicates an open handle within this process.
    let copied = unsafe {
        let this = GetCurrentProcess();
        DuplicateHandle(this, handle, this, &mut copy, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    (copied != 0).then_some(Owned(copy))
}

/// The arguments a process was started with, after its program.
fn arguments_of(process: HANDLE) -> Option<Vec<String>> {
    // Aligned for the UNICODE_STRING at its start.
    let mut buffer = vec![0u64; 512];
    loop {
        let size = u32::try_from(buffer.len() * 8).ok()?;
        let mut needed = 0u32;
        // SAFETY: `buffer` is writable for `size` bytes.
        let status = unsafe {
            NtQueryInformationProcess(
                process,
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast(),
                size,
                &mut needed,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH && needed > size {
            buffer.resize((needed as usize).div_ceil(8), 0);
            continue;
        }
        if status < 0 {
            return None;
        }
        break;
    }
    // SAFETY: the call wrote a UNICODE_STRING whose text follows it in `buffer`.
    let line = unsafe {
        let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
        if text.Buffer.is_null() {
            return Some(Vec::new());
        }
        std::slice::from_raw_parts(text.Buffer, usize::from(text.Length) / 2)
    };
    Some(split(line))
}

/// `line` split as Windows programs split their command line, without the
/// program.
fn split(line: &[u16]) -> Vec<String> {
    // For an empty line Windows substitutes this process's own image path.
    // A space in that path would become an argument of the other program.
    if line.first().is_none_or(|&unit| unit == 0) {
        return Vec::new();
    }
    let line: Vec<u16> = line.iter().copied().chain([0]).collect();
    let mut count = 0;
    // SAFETY: `line` is NUL-terminated; the array is freed below.
    let argv = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
    if argv.is_null() {
        return Vec::new();
    }
    let arguments = (1..usize::try_from(count).unwrap_or(0))
        .map(|index| {
            // SAFETY: CommandLineToArgvW returned `count` NUL-terminated strings.
            unsafe {
                let argument = *argv.add(index);
                let length = (0..).take_while(|&at| *argument.add(at) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(argument, length))
            }
        })
        .collect();
    // SAFETY: allocated by CommandLineToArgvW.
    unsafe { LocalFree(argv.cast()) };
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_command_line_as_windows_does() {
        let line: Vec<u16> = r#""C:\Users\me\AppData\Local\Discord\phoenix-2.0.1\Discord.exe" --url -- "discord://-/channels/@me" --type=gpu"#
            .encode_utf16()
            .collect();
        assert_eq!(split(&line), ["--url", "--", "discord://-/channels/@me", "--type=gpu"]);
        assert!(split(&[]).is_empty());
        assert!(split(&[0]).is_empty());
    }
}
