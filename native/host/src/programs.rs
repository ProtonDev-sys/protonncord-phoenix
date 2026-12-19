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

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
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

/// Ends every run under way for a plugin generation.
pub(crate) fn revoke(owner: u64) {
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
    let path = find(program, std::env::var_os("PATH")).ok_or(Refused::Missing)?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let _ = std::fs::remove_dir_all(&root);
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
