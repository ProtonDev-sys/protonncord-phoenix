//! Programs a plugin runs, for `protoncord.desktop`'s `run`: an AI tool's
//! command line, say, that a plugin's sandbox cannot start itself.
//!
//! Only programs the plugin names under `permissions.run`, and the user
//! allowed, are run. They are found on Phoenix's `PATH` by their bare name,
//! in folders written out whole, and run as the user outside the sandbox,
//! with Phoenix's environment, in the plugin's data folder and without a
//! window. A run may set variables over that environment, but only the
//! program's own, named after it (`GROK_HOME` for `grok`): settings its
//! arguments could carry as well, never where programs or their libraries
//! are found. Nothing passes through a shell: the arguments go to the program
//! as they are, and a batch file (`.cmd`, `.bat`) is refused any argument
//! that `cmd.exe` would read as more than text. Each run is in a job of its
//! own, so ending it ends whatever it started, and the plugin unloading
//! ends every run it has.
//!
//! A program may also be started and left running (`start`), for a plugin
//! that talks to it over its standard input and output as an editor talks
//! to a language server: the same program, found the same way, in a job of
//! its own, ended by `end`, by the plugin unloading, or when the host ends.

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{Read, Write},
    os::windows::{ffi::OsStrExt, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{ACL, GetFileSecurityW, GetSecurityDescriptorSacl, LABEL_SECURITY_INFORMATION},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        },
        Threading::CREATE_NO_WINDOW,
    },
};

/// The longest a run may take, and how long it takes when not said.
pub(crate) const MOST_TIME: Duration = Duration::from_millis(protoncord_phoenix_api::MAX_RUN_TIMEOUT_MS as u64);
const DEFAULT_TIME: Duration = Duration::from_secs(60);
/// The most a program may print, and how much when not said.
const MOST_OUTPUT: u64 = 64 << 20;
const DEFAULT_OUTPUT: u64 = 1 << 20;
/// The most arguments one run may have.
const MOST_ARGUMENTS: usize = 64;
/// The most variables one run may set.
const MOST_VARIABLES: usize = 32;
/// The extensions a bare name is looked for with, in this order.
const EXTENSIONS: [&str; 4] = ["exe", "com", "cmd", "bat"];
/// What `cmd.exe` reads in a batch file's arguments as more than text.
const BATCH_SPECIAL: [char; 10] = ['"', '%', '!', '^', '&', '|', '<', '>', '(', ')'];

/// The runs under way, by a number of their own: whose they are, and their
/// job. Whoever takes a run out of here ends its job.
static RUNNING: LazyLock<Mutex<HashMap<u64, (u64, usize)>>> = LazyLock::new(Mutex::default);
static NEXT_RUN: AtomicU64 = AtomicU64::new(1);

/// Ends every run under way for a plugin generation, and every program it
/// left running.
pub(crate) fn revoke(owner: u64) {
    let ended: Vec<Arc<Session>> = {
        let mut sessions = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
        let ids: Vec<u64> = sessions.iter().filter(|(_, session)| session.owner == owner).map(|(id, _)| *id).collect();
        ids.into_iter().filter_map(|id| sessions.remove(&id)).collect()
    };
    for session in ended {
        session.end();
    }
    let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let ended: Vec<u64> = running.iter().filter(|(_, held)| held.0 == owner).map(|(id, _)| *id).collect();
    for id in ended {
        if let Some((_, job)) = running.remove(&id) {
            // SAFETY: the job was open while it was listed; the run closes
            // its own handle once it sees it was taken out.
            unsafe { TerminateJobObject(job as HANDLE, 1) };
        }
    }
}

/// Why a run did not end with an answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Not a run the host makes: the reason is for the log.
    Invalid(&'static str),
    /// No such program on `PATH`.
    Missing,
    Timeout,
    TooLarge,
    /// The plugin was stopped meanwhile.
    Revoked,
    /// The plugin already has as many programs running as it may.
    Busy,
    Failed(String),
}

/// How a run ended.
#[derive(Debug)]
pub(crate) struct Ran {
    pub(crate) code: i32,
    pub(crate) output: Vec<u8>,
    pub(crate) errors: Vec<u8>,
}

/// The arguments as the plugin wrote them, one a line.
pub(crate) fn arguments(text: &str) -> Result<Vec<&str>, Refused> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let Some(lines) = text.strip_suffix('\n') else {
        return Err(Refused::Invalid("the last argument is not ended by a line end"));
    };
    let arguments: Vec<&str> = lines.split('\n').collect();
    if arguments.len() > MOST_ARGUMENTS {
        return Err(Refused::Invalid("too many arguments"));
    }
    if arguments.iter().any(|argument| argument.chars().any(char::is_control)) {
        return Err(Refused::Invalid("an argument holds a control character"));
    }
    Ok(arguments)
}

/// What a variable's name starts with to be `program`'s own: its name in
/// capitals, what is not a letter or digit as `_`, and a `_`.
fn own_prefix(program: &str) -> String {
    let mut prefix: String =
        program.chars().map(|character| if character.is_ascii_alphanumeric() { character.to_ascii_uppercase() } else { '_' }).collect();
    prefix.push('_');
    prefix
}

/// The variables a run sets, as the plugin wrote them: `NAME=value`, one a
/// line. Only `program`'s own settings may be set, which its arguments
/// could as well: a name starts with [`own_prefix`], so nothing here says
/// where programs or their libraries are found.
pub(crate) fn environment<'a>(program: &str, text: &'a str) -> Result<Vec<(&'a str, &'a str)>, Refused> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let Some(lines) = text.strip_suffix('\n') else {
        return Err(Refused::Invalid("the last variable is not ended by a line end"));
    };
    let prefix = own_prefix(program);
    let mut variables = Vec::new();
    for line in lines.split('\n') {
        let Some((name, value)) = line.split_once('=') else {
            return Err(Refused::Invalid("a variable has no ="));
        };
        let named = name.len() > prefix.len()
            && name.starts_with(&prefix)
            && name.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        if !named {
            return Err(Refused::Invalid("a variable is not one of the program's own"));
        }
        if value.chars().any(char::is_control) {
            return Err(Refused::Invalid("a variable holds a control character"));
        }
        if variables.iter().any(|(known, _)| *known == name) {
            return Err(Refused::Invalid("a variable is set twice"));
        }
        variables.push((name, value));
    }
    if variables.len() > MOST_VARIABLES {
        return Err(Refused::Invalid("too many variables"));
    }
    Ok(variables)
}

/// Where `name` is on `path` (a `PATH` value): the first folder, written out
/// whole, holding it with one of [`EXTENSIONS`].
pub(crate) fn find(name: &str, path: Option<OsString>) -> Option<PathBuf> {
    std::env::split_paths(&path?)
        .filter(|folder| folder.is_absolute())
        .flat_map(|folder| EXTENSIONS.map(|extension| folder.join(format!("{name}.{extension}"))))
        .find(|file| file.is_file())
}

/// Where `name` is for a plugin whose folder is `folder`: on `PATH`, or
/// else where the plugin put a copy of its own, `programs\<name>\<name>.exe`,
/// `programs\<name>\bin\<name>.exe` or, in a Python environment made there,
/// `programs\<name>\Scripts\<name>.exe` in its folder; and with none of
/// those the batch file (`.cmd` or `.bat`) that starts one written in Java,
/// say, in the first two. `PATH` comes first, so a plugin never stands in
/// for a program the user has.
pub(crate) fn locate(name: &str, folder: &Path) -> Option<PathBuf> {
    find(name, std::env::var_os("PATH")).or_else(|| own(name, folder))
}

fn own(name: &str, folder: &Path) -> Option<PathBuf> {
    let home = folder.join("programs").join(name);
    let found = [("", "exe"), ("bin", "exe"), ("Scripts", "exe"), ("", "cmd"), ("bin", "cmd"), ("", "bat"), ("bin", "bat")]
        .map(|(inside, extension)| home.join(inside).join(format!("{name}.{extension}")))
        .into_iter()
        .find(|file| file.is_file())?;
    take_over(&found);
    Some(found)
}

/// Whether `file` carries a mandatory label below medium, as everything a
/// plugin writes from its sandbox does.
fn labelled_low(file: &Path) -> bool {
    let name: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut needed = 0u32;
    // SAFETY: a size query of a NUL-terminated name.
    unsafe { GetFileSecurityW(name.as_ptr(), LABEL_SECURITY_INFORMATION, std::ptr::null_mut(), 0, &mut needed) };
    if needed == 0 {
        return false;
    }
    let mut descriptor = vec![0u64; (needed as usize).div_ceil(8)];
    let mut present = 0;
    let mut defaulted = 0;
    let mut list: *mut ACL = std::ptr::null_mut();
    // SAFETY: the buffer is as large as asked for, and aligned; the list
    // points into it, read while it lives.
    let entries = unsafe {
        if GetFileSecurityW(name.as_ptr(), LABEL_SECURITY_INFORMATION, descriptor.as_mut_ptr().cast(), needed, &mut needed) == 0
            || GetSecurityDescriptorSacl(descriptor.as_mut_ptr().cast(), &mut present, &mut list, &mut defaulted) == 0
            || present == 0
            || list.is_null()
        {
            return false;
        }
        let header = list.read_unaligned();
        (std::slice::from_raw_parts(list.cast::<u8>(), usize::from(header.AclSize)).to_vec(), header.AceCount)
    };
    let (bytes, count) = entries;
    let mut at = size_of::<ACL>();
    for _ in 0..count {
        let Some(entry) = bytes.get(at..at + 4) else { break };
        let size = usize::from(u16::from_le_bytes([entry[2], entry[3]]));
        // A mandatory label: its header and mask, then the label's SID,
        // S-1-16-<level>.
        if entry[0] == 0x11
            && let Some(sid) = bytes.get(at + 8..at + size)
            && sid.len() >= 12
            && sid[1] == 1
            && sid[7] == 16
        {
            return u32::from_le_bytes([sid[8], sid[9], sid[10], sid[11]]) < 0x2000;
        }
        if size == 0 {
            break;
        }
        at += size;
    }
    false
}

/// Windows starts a program at no higher an integrity level than its
/// file's label, so a copy the plugin wrote from its sandbox would run low,
/// unable to read the files beside it or use the desktop, not as the user
/// the user allowed it to run as. The host writes it again as its own,
/// unlabelled, when it is labelled low; a copy that is running is left as
/// it is.
fn take_over(file: &Path) {
    if !labelled_low(file) {
        return;
    }
    let mut taken = file.as_os_str().to_owned();
    taken.push(".taken");
    let taken = PathBuf::from(taken);
    let written = std::fs::read(file).and_then(|bytes| std::fs::write(&taken, bytes)).and_then(|()| std::fs::rename(&taken, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&taken);
    }
}

fn batch(program: &Path) -> bool {
    program
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat"))
}

/// A job that ends what is in it when it is closed or the host ends.
struct Job(HANDLE);

impl Job {
    fn new() -> Result<Self, Refused> {
        // SAFETY: an unnamed job with default security; the limits are a
        // plain structure written before the call reads it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(Refused::Failed(format!("cannot make a job: {}", std::io::Error::last_os_error())));
            }
            let job = Self(job);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            let set = SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 {
                return Err(Refused::Failed(format!("cannot limit a job: {}", std::io::Error::last_os_error())));
            }
            Ok(job)
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: owned here and closed once, which ends what is left in it.
        unsafe { CloseHandle(self.0) };
    }
}

/// Listed in [`RUNNING`] while the run is under way.
struct Listed(u64);

impl Listed {
    /// Whether [`revoke`] took it out, ending the run.
    fn revoked(&self) -> bool {
        !RUNNING.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&self.0)
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        RUNNING.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.0);
    }
}

/// Reads all of `from`, keeping at most `keep` bytes, and sets `more` once
/// there was more than that.
fn drain(mut from: impl Read, keep: usize, more: &AtomicBool, mut copy: Option<std::fs::File>) -> Vec<u8> {
    let (mut kept, mut buffer) = (Vec::new(), [0u8; 16 * 1024]);
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => return kept,
            Ok(read) => {
                let room = keep.saturating_sub(kept.len());
                let taken = &buffer[..read.min(room)];
                kept.extend_from_slice(taken);
                // The copy is for the plugin to read while it runs: a
                // write it refuses leaves it as it was.
                if let Some(file) = copy.as_mut()
                    && file.write_all(taken).and_then(|()| file.flush()).is_err()
                {
                    copy = None;
                }
                if read > room {
                    more.store(true, Ordering::Relaxed);
                }
            }
        }
    }
}

/// Runs `program` (found on Phoenix's `PATH`) for the plugin generation
/// `owner`, in `folder`, with `environment` set over Phoenix's own, and
/// waits for it. What it prints also goes to `output_file`, if any, as it
/// prints it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    owner: u64,
    program: &str,
    arguments: &[&str],
    environment: &[(&str, &str)],
    input: &[u8],
    folder: &Path,
    output_file: Option<&Path>,
    timeout_ms: u32,
    max_output: u64,
) -> Result<Ran, Refused> {
    let timeout = match timeout_ms {
        0 => DEFAULT_TIME,
        ms => Duration::from_millis(u64::from(ms)),
    };
    if timeout > MOST_TIME {
        return Err(Refused::Invalid("the time allowed is too long"));
    }
    let max_output = match max_output {
        0 => DEFAULT_OUTPUT,
        most if most > MOST_OUTPUT => return Err(Refused::Invalid("the output allowed is too large")),
        most => most,
    } as usize;
    let path = locate(program, folder).ok_or(Refused::Missing)?;
    if batch(&path) && arguments.iter().any(|argument| argument.contains(BATCH_SPECIAL)) {
        return Err(Refused::Invalid("an argument to a batch file holds a character cmd.exe reads"));
    }
    // A batch file may write a variable out where `cmd.exe` reads it again.
    if batch(&path) && environment.iter().any(|(_, value)| value.contains(BATCH_SPECIAL)) {
        return Err(Refused::Invalid("a variable for a batch file holds a character cmd.exe reads"));
    }
    let copy = match output_file {
        Some(file) => Some(std::fs::File::create(file).map_err(|error| Refused::Failed(format!("cannot make its output file: {error}")))?),
        None => None,
    };
    let job = Job::new()?;
    let mut child = Command::new(&path)
        .args(arguments)
        .envs(environment.iter().copied())
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Refused::Missing,
            _ => Refused::Failed(format!("cannot start it: {error}")),
        })?;
    // SAFETY: both handles are open; a process that is already in a job
    // goes into this one as well.
    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Refused::Failed(format!("cannot put it in a job: {}", std::io::Error::last_os_error())));
    }
    let id = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner).insert(id, (owner, job.0 as usize));
    let listed = Listed(id);

    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let input = input.to_vec();
    let writer = thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            // A program that stops reading early ends the write; what it
            // prints still counts.
            let _ = stdin.write_all(&input);
        }
    });
    let too_much = Arc::new(AtomicBool::new(false));
    let printed = thread::spawn({
        let too_much = Arc::clone(&too_much);
        move || stdout.map_or_else(Vec::new, |stdout| drain(stdout, max_output, &too_much, copy))
    });
    // Error output past what is kept is read and dropped.
    let failed = thread::spawn(move || {
        stderr.map_or_else(Vec::new, |stderr| drain(stderr, protoncord_phoenix_api::MAX_RUN_ERRORS, &AtomicBool::new(false), None))
    });

    let deadline = Instant::now() + timeout;
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if listed.revoked() => break Err(Refused::Revoked),
            Ok(None) if Instant::now() >= deadline => break Err(Refused::Timeout),
            Ok(None) if too_much.load(Ordering::Relaxed) => break Err(Refused::TooLarge),
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(error) => break Err(Refused::Failed(format!("cannot wait for it: {error}"))),
        }
    };
    // Whatever it started ends with it, so that its output closes.
    // SAFETY: the job is open until `job` drops below.
    unsafe { TerminateJobObject(job.0, 1) };
    let _ = child.wait();
    let _ = writer.join();
    let output = printed.join().unwrap_or_default();
    let errors = failed.join().unwrap_or_default();
    let revoked = listed.revoked();
    drop(listed);
    drop(job);
    let status = ended?;
    if revoked {
        return Err(Refused::Revoked);
    }
    if too_much.load(Ordering::Relaxed) {
        return Err(Refused::TooLarge);
    }
    Ok(Ran { code: status.code().unwrap_or(-1), output, errors })
}

/// The most a program left running may have printed and not yet been
/// read; past that it is ended.
const MOST_UNREAD: usize = 64 << 20;

/// A program a plugin left running.
struct Session {
    owner: u64,
    job: Job,
    /// Its name, and how it ended once its output did: its exit code, if
    /// it gave one in time, told once.
    program: String,
    child: Mutex<Option<std::process::Child>>,
    ended: Mutex<Option<Option<i32>>>,
    input: Mutex<Option<std::process::ChildStdin>>,
    /// What it printed and nobody has read, and whether its output ended.
    output: Mutex<(Vec<u8>, bool)>,
    printed: std::sync::Condvar,
}

// SAFETY: the job handle is used only to end the job, from any thread.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Session {
    fn end(&self) {
        // SAFETY: the job is open while the session is.
        unsafe { TerminateJobObject(self.job.0, 1) };
        self.input.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

static SESSIONS: LazyLock<Mutex<HashMap<u64, Arc<Session>>>> = LazyLock::new(Mutex::default);

/// How a program the plugin `owner` left running ended, once its output
/// did: its name and exit code. Told once.
pub(crate) fn ended(owner: u64, handle: u64) -> Option<(String, Option<i32>)> {
    let session = session(owner, handle)?;
    let code = session.ended.lock().unwrap_or_else(PoisonError::into_inner).take()?;
    Some((session.program.clone(), code))
}

/// A program the plugin `owner` has running, by its handle.
fn session(owner: u64, handle: u64) -> Option<Arc<Session>> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner).get(&handle).filter(|session| session.owner == owner).cloned()
}

/// Starts `program` for the plugin generation `owner` and leaves it
/// running, having written `input` to it. Returns its handle.
pub(crate) fn start(
    owner: u64,
    program: &str,
    arguments: &[&str],
    environment: &[(&str, &str)],
    input: &[u8],
    folder: &Path,
) -> Result<u64, Refused> {
    let path = locate(program, folder).ok_or(Refused::Missing)?;
    if batch(&path)
        && (arguments.iter().any(|argument| argument.contains(BATCH_SPECIAL))
            || environment.iter().any(|(_, value)| value.contains(BATCH_SPECIAL)))
    {
        return Err(Refused::Invalid("a batch file's arguments or variables hold a character cmd.exe reads"));
    }
    let running = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner).values().filter(|session| session.owner == owner).count();
    if running >= protoncord_phoenix_api::MAX_PROCESSES {
        return Err(Refused::Busy);
    }
    let job = Job::new()?;
    let mut child = Command::new(&path)
        .args(arguments)
        .envs(environment.iter().copied())
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Refused::Missing,
            _ => Refused::Failed(format!("cannot start it: {error}")),
        })?;
    // SAFETY: both handles are open.
    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Refused::Failed(format!("cannot put it in a job: {}", std::io::Error::last_os_error())));
    }
    let mut stdin = child.stdin.take();
    if let Some(writer) = stdin.as_mut()
        && !input.is_empty()
        && writer.write_all(input).and_then(|()| writer.flush()).is_err()
    {
        stdin = None;
    }
    let stdout = child.stdout.take();
    let session = Arc::new(Session {
        owner,
        job,
        program: program.to_owned(),
        child: Mutex::new(Some(child)),
        ended: Mutex::new(None),
        input: Mutex::new(stdin),
        output: Mutex::new((Vec::new(), false)),
        printed: std::sync::Condvar::new(),
    });
    let reading = Arc::downgrade(&session);
    let _ = thread::Builder::new().name("protoncord-program-output".into()).spawn(move || {
        let mut buffer = vec![0u8; 64 * 1024];
        let mut stdout = stdout;
        loop {
            let read = stdout.as_mut().map_or(Ok(0), |stdout| stdout.read(&mut buffer));
            let Some(session) = reading.upgrade() else { return };
            if matches!(read, Ok(0) | Err(_)) {
                // Its exit code, if it ends soon after its output does.
                let child = session.child.lock().unwrap_or_else(PoisonError::into_inner).take();
                let code = child.and_then(|mut child| {
                    let deadline = Instant::now() + Duration::from_secs(1);
                    loop {
                        match child.try_wait() {
                            Ok(Some(status)) => return status.code(),
                            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                            _ => return None,
                        }
                    }
                });
                *session.ended.lock().unwrap_or_else(PoisonError::into_inner) = Some(code);
            }
            let mut output = session.output.lock().unwrap_or_else(PoisonError::into_inner);
            match read {
                Ok(0) | Err(_) => {
                    output.1 = true;
                    session.printed.notify_all();
                    return;
                }
                Ok(read) => {
                    output.0.extend_from_slice(&buffer[..read]);
                    let unread = output.0.len();
                    session.printed.notify_all();
                    drop(output);
                    if unread > MOST_UNREAD {
                        session.end();
                    }
                }
            }
        }
    });
    let id = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner).insert(id, session);
    Ok(id)
}

/// Writes to the standard input of a program the plugin left running.
/// `false` once it has ended, or for a handle that is not the plugin's.
pub(crate) fn write(owner: u64, handle: u64, bytes: &[u8]) -> bool {
    let Some(session) = session(owner, handle) else { return false };
    let mut input = session.input.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(writer) = input.as_mut() else { return false };
    if writer.write_all(bytes).and_then(|()| writer.flush()).is_ok() {
        return true;
    }
    *input = None;
    false
}

/// Why a read gave nothing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unread {
    /// Nothing came in the time allowed.
    Waited,
    /// It ended and everything it printed was read, or it is not the
    /// plugin's.
    Ended,
}

/// What a program the plugin left running printed since the last read, at
/// most `most` bytes, waiting up to `wait` for something.
pub(crate) fn read(owner: u64, handle: u64, wait: Duration, most: usize) -> Result<Vec<u8>, Unread> {
    let session = session(owner, handle).ok_or(Unread::Ended)?;
    let deadline = Instant::now() + wait;
    let mut output = session.output.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if !output.0.is_empty() {
            let taken = output.0.len().min(most);
            return Ok(output.0.drain(..taken).collect());
        }
        if output.1 {
            return Err(Unread::Ended);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Unread::Waited);
        }
        // A plugin that unloads while this waits ends the program, whose
        // output then ends.
        output = session.printed.wait_timeout(output, left).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// Ends a program the plugin left running. `false` for a handle that is
/// not the plugin's.
pub(crate) fn end(owner: u64, handle: u64) -> bool {
    let mut sessions = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    if !sessions.get(&handle).is_some_and(|session| session.owner == owner) {
        return false;
    }
    let session = sessions.remove(&handle);
    drop(sessions);
    if let Some(session) = session {
        session.end();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_left_running_answers_until_it_is_ended() {
        let folder = std::env::temp_dir();
        let owner = u64::MAX - 5;
        // `cmd` without arguments reads commands from its input as they come.
        let handle = start(owner, "cmd", &["/q", "/k", "prompt $g"], &[], b"echo first\r\n", &folder).unwrap();
        let mut seen = Vec::new();
        // Long for a PC that is busy building: it ends as soon as it is read.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !String::from_utf8_lossy(&seen).contains("first") && Instant::now() < deadline {
            if let Ok(bytes) = read(owner, handle, Duration::from_millis(500), 1 << 20) {
                seen.extend(bytes);
            }
        }
        assert!(String::from_utf8_lossy(&seen).contains("first"), "{}", String::from_utf8_lossy(&seen));
        assert!(write(owner, handle, b"echo second\r\n"));
        let mut seen = Vec::new();
        while !String::from_utf8_lossy(&seen).contains("second") && Instant::now() < deadline {
            if let Ok(bytes) = read(owner, handle, Duration::from_millis(500), 1 << 20) {
                seen.extend(bytes);
            }
        }
        assert!(String::from_utf8_lossy(&seen).contains("second"));
        // Another plugin cannot touch it.
        assert!(!write(owner - 1, handle, b"exit\r\n"));
        assert_eq!(read(owner - 1, handle, Duration::ZERO, 10), Err(Unread::Ended));
        assert!(!end(owner - 1, handle));
        assert!(end(owner, handle));
        assert!(!write(owner, handle, b"x"));
        assert_eq!(read(owner, handle, Duration::ZERO, 10), Err(Unread::Ended));
    }

    #[test]
    fn a_plugin_keeps_only_so_many_running_and_unloading_ends_them() {
        let folder = std::env::temp_dir();
        let owner = u64::MAX - 6;
        let handles: Vec<u64> = (0..protoncord_phoenix_api::MAX_PROCESSES)
            .map(|_| start(owner, "cmd", &["/q", "/k"], &[], b"", &folder).unwrap())
            .collect();
        assert_eq!(start(owner, "cmd", &["/q", "/k"], &[], b"", &folder), Err(Refused::Busy));
        revoke(owner);
        for handle in handles {
            assert!(!write(owner, handle, b"x"));
        }
        assert!(start(owner, "cmd", &["/q", "/k"], &[], b"", &folder).is_ok());
        revoke(owner);
    }

    #[test]
    fn arguments_are_one_a_line() {
        assert_eq!(arguments(""), Ok(Vec::new()));
        assert_eq!(arguments("-p\n--model\nopus\n"), Ok(vec!["-p", "--model", "opus"]));
        assert_eq!(arguments("a b\n\n"), Ok(vec!["a b", ""]));
        assert!(arguments("-p").is_err(), "the last one is ended too");
        assert!(arguments("a\tb\n").is_err());
        assert!(arguments("a\rb\n").is_err());
        assert!(arguments(&"a\n".repeat(MOST_ARGUMENTS + 1)).is_err());
    }

    #[test]
    fn only_a_programs_own_variables_are_set() {
        assert_eq!(environment("grok", ""), Ok(Vec::new()));
        assert_eq!(
            environment("grok", "GROK_CLAUDE_MCPS_ENABLED=false\nGROK_HOME=C:\\a b\\=x\n"),
            Ok(vec![("GROK_CLAUDE_MCPS_ENABLED", "false"), ("GROK_HOME", "C:\\a b\\=x")])
        );
        assert_eq!(environment("my-tool.2", "MY_TOOL_2_MODE=\n"), Ok(vec![("MY_TOOL_2_MODE", "")]));
        for other in ["PATH=C:\\x\n", "GROK=1\n", "GROK_=1\n", "grok_home=1\n", "XGROK_HOME=1\n", "GROK_HOME\n", "GROK_A=1\nPATHEXT=.x\n"] {
            assert!(environment("grok", other).is_err(), "{other:?}");
        }
        assert!(environment("grok", "GROK_A=1").is_err(), "the last one is ended too");
        assert!(environment("grok", "GROK_A=a\tb\n").is_err());
        assert!(environment("grok", "GROK_A=1\nGROK_A=2\n").is_err());
        let many: String = (0..=MOST_VARIABLES).map(|number| format!("GROK_V{number}=1\n")).collect();
        assert!(environment("grok", &many).is_err());
    }

    #[test]
    fn programs_are_found_in_whole_folders_only() {
        let root = std::env::temp_dir().join(format!("protoncord-programs-{}", std::process::id()));
        let (first, second) = (root.join("first"), root.join("second"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("tool.cmd"), b"@echo off\r\n").unwrap();
        std::fs::write(first.join("tool.txt"), b"").unwrap();
        let path = std::env::join_paths([first.clone(), PathBuf::from("relative"), second.clone()]).unwrap();
        assert_eq!(find("tool", Some(path.clone())), Some(second.join("tool.cmd")));
        std::fs::write(first.join("tool.exe"), b"").unwrap();
        assert_eq!(find("tool", Some(path.clone())), Some(first.join("tool.exe")));
        assert_eq!(find("other", Some(path)), None);
        assert_eq!(find("tool", None), None);
        // A plugin's own copy, in its folder.
        let plugin = root.join("plugin");
        std::fs::create_dir_all(plugin.join("programs").join("lsp").join("bin")).unwrap();
        assert_eq!(own("lsp", &plugin), None);
        std::fs::write(plugin.join("programs").join("lsp").join("bin").join("lsp.exe"), b"").unwrap();
        assert_eq!(own("lsp", &plugin), Some(plugin.join("programs").join("lsp").join("bin").join("lsp.exe")));
        std::fs::write(plugin.join("programs").join("lsp").join("lsp.cmd"), b"").unwrap();
        assert_eq!(own("lsp", &plugin), Some(plugin.join("programs").join("lsp").join("bin").join("lsp.exe")), "a program first");
        // One that a batch file starts.
        std::fs::create_dir_all(plugin.join("programs").join("jls").join("bin")).unwrap();
        std::fs::write(plugin.join("programs").join("jls").join("bin").join("jls.sh"), b"").unwrap();
        assert_eq!(own("jls", &plugin), None);
        std::fs::write(plugin.join("programs").join("jls").join("bin").join("jls.bat"), b"").unwrap();
        assert_eq!(own("jls", &plugin), Some(plugin.join("programs").join("jls").join("bin").join("jls.bat")));
        // A Python environment's own program.
        std::fs::create_dir_all(plugin.join("programs").join("pylsp").join("Scripts")).unwrap();
        std::fs::write(plugin.join("programs").join("pylsp").join("Scripts").join("pylsp.exe"), b"").unwrap();
        assert_eq!(own("pylsp", &plugin), Some(plugin.join("programs").join("pylsp").join("Scripts").join("pylsp.exe")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_copy_written_from_the_sandbox_is_taken_over() {
        let folder = std::env::temp_dir().join(format!("protoncord-take-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let home = folder.join("programs").join("tool");
        std::fs::create_dir_all(&home).unwrap();
        let file = home.join("tool.exe");
        std::fs::write(&file, b"MZ tool").unwrap();
        assert!(!labelled_low(&file));
        // Labelled low, as the sandbox's files are.
        let labelled = Command::new("icacls").arg(&file).args(["/setintegritylevel", "low"]).output().unwrap();
        assert!(labelled.status.success(), "{}", String::from_utf8_lossy(&labelled.stdout));
        assert!(labelled_low(&file));
        assert_eq!(own("tool", &folder), Some(file.clone()));
        assert!(!labelled_low(&file), "written again by the host");
        assert_eq!(std::fs::read(&file).unwrap(), b"MZ tool");
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 1, "nothing left beside it");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_program_gets_its_input_and_gives_its_output() {
        let folder = std::env::temp_dir();
        // `sort` reads everything it is given and prints it back in order.
        let ran = run(u64::MAX - 1, "sort", &[], &[], b"b\r\na\r\n", &folder, None, 10_000, 0).unwrap();
        assert_eq!(ran.code, 0);
        assert_eq!(String::from_utf8_lossy(&ran.output).replace("\r\n", "\n"), "a\nb\n");
        assert_eq!(run(u64::MAX - 1, "no-such-program-here", &[], &[], b"", &folder, None, 1_000, 0).unwrap_err(), Refused::Missing);
        // What it prints goes to the output file too.
        let copy = folder.join(format!("protoncord-run-copy-{}.txt", std::process::id()));
        let ran = run(u64::MAX - 1, "sort", &[], &[], b"d\r\nc\r\n", &folder, Some(&copy), 10_000, 0).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), ran.output);
        let _ = std::fs::remove_file(&copy);
        let large = "x\r\n".repeat(4096);
        assert_eq!(run(u64::MAX - 1, "sort", &[], &[], large.as_bytes(), &folder, None, 10_000, 100).unwrap_err(), Refused::TooLarge);
    }

    #[test]
    fn a_program_gets_the_variables_set_for_it() {
        let folder = std::env::temp_dir();
        let said = [("CMD_SAID", "two words")];
        let ran = run(u64::MAX - 4, "cmd", &["/d", "/c", "echo %CMD_SAID% %CMD_UNSAID%"], &said, b"", &folder, None, 10_000, 0).unwrap();
        assert_eq!(String::from_utf8_lossy(&ran.output).trim(), "two words %CMD_UNSAID%");
    }

    #[test]
    fn a_run_ends_on_time_and_when_its_plugin_stops() {
        let folder = std::env::temp_dir();
        // `ping` to no one waits about a second a try.
        let waiting = ["-n", "30", "127.0.0.1"];
        let started = Instant::now();
        assert_eq!(run(u64::MAX - 2, "ping", &waiting, &[], b"", &folder, None, 500, 0).unwrap_err(), Refused::Timeout);
        assert!(started.elapsed() < Duration::from_secs(10));
        let stopper = thread::spawn(|| {
            thread::sleep(Duration::from_millis(500));
            revoke(u64::MAX - 3);
        });
        let started = Instant::now();
        assert_eq!(run(u64::MAX - 3, "ping", &waiting, &[], b"", &folder, None, 60_000, 0).unwrap_err(), Refused::Revoked);
        assert!(started.elapsed() < Duration::from_secs(10));
        stopper.join().unwrap();
    }
}
