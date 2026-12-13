//! Keeps a hook that crashed Discord from crashing it again.
//!
//! Each start records what ProtonnCord changed in that Phoenix process: the
//! host's own address range, and for each feature the Phoenix functions it
//! patched and the detours it sends them to. At the next start, if Phoenix
//! left a crash dump (`wer-<pid>-<ms>.dmp`) for one of those processes, the
//! stack of the thread that crashed is read for return addresses into them:
//!
//! - a feature whose detour, or whose patched Phoenix function, is on that
//!   stack is turned off;
//! - if the host is on the stack but no feature is, or Discord crashes again
//!   at the next start whatever is on its stack, ProtonnCord turns itself
//!   off entirely.
//!
//! Restrictions follow the exact pair of Discord and ProtonnCord builds,
//! including on rollback. Two processes lost during preparation also pause
//! the host, even if Discord had no opportunity to leave a dump. Discord
//! owns its own boot state and remains in control of its recovery policy.

use crate::compatibility::{self, Record};
use protoncord_hook::{Image, hook::Footprint};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

/// Why a feature is not installed while the guard has it off.
const FEATURE_OFF: &str = "turned off because Discord crashed while it was running. \
It comes back on after the next Discord or ProtonnCord update.";
/// Why nothing is installed while the guard has ProtonnCord off.
const ALL_OFF: &str = "ProtonnCord paused for this build after a crash or repeated startup failures. \
It comes back on after the next Discord or ProtonnCord update.";
/// The most Phoenix processes remembered at once (a second instance starts
/// while the first runs).
const MOST_SESSIONS: usize = 8;
/// How many crash dumps the guard keeps a copy of.
const KEPT_DUMPS: usize = 3;
/// How much of the crashed thread's stack is read, from where it crashed.
const STACK_READ: usize = 1 << 20;
const MAX_STATE: usize = 2 << 20;
/// Never copy a full process dump while Discord is starting.
const MAX_KEPT_BYTES: u64 = 32 << 20;

#[derive(Serialize, Deserialize, Default)]
struct State {
    /// The Phoenix and host builds this state is about.
    build: String,
    /// Whether ProtonnCord installs nothing.
    #[serde(default)]
    off: bool,
    /// Features turned off, by name.
    #[serde(default)]
    disabled: BTreeSet<String>,
    /// Consecutive crashes or processes lost during host preparation.
    #[serde(default)]
    crashes: u32,
    /// The Phoenix processes ProtonnCord ran in that have not been looked at
    /// since they ended.
    #[serde(default)]
    sessions: Vec<Session>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Session {
    pid: u32,
    /// Cleared as soon as preparation finishes, before Discord gets control.
    /// A process that died here may have left no Discord crash dump at all.
    #[serde(default)]
    preparing: bool,
    /// When it started, in milliseconds since 1970.
    started: u64,
    /// Where Phoenix's image was mapped.
    phoenix: usize,
    /// Where the host's image was mapped, `[start, end)`.
    host: (usize, usize),
    features: Vec<Feature>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Feature {
    name: String,
    /// The Phoenix functions it patched, `[start, end)`, as mapped then.
    functions: Vec<(usize, usize)>,
    /// Its detours in the host, as RVA ranges `[start, end)`.
    detours: Vec<(usize, usize)>,
}

/// What the guard decided at this start, and the session being recorded.
struct Guard {
    path: PathBuf,
    state: State,
    /// This process, recorded once startup has installed everything.
    session: Session,
    /// What this start decided, for the log.
    notes: Vec<String>,
}

static GUARD: Mutex<Option<Guard>> = Mutex::new(None);
/// The host's own image, for its function ranges.
static HOST: OnceLock<Option<Image>> = OnceLock::new();

/// Whether ProtonnCord should install anything in this process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    On,
    Off,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

/// The image this code is in: the host DLL, or a test's executable.
fn host_image() -> Option<&'static Image> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
    };
    HOST.get_or_init(|| {
        let mut module = std::ptr::null_mut();
        // SAFETY: looks up the module holding this function, without
        // changing its reference count; it stays mapped while its code runs.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                host_image as *const () as *const u16,
                &mut module,
            )
        };
        // SAFETY: as above, a loaded module's base.
        (found != 0 && !module.is_null()).then(|| unsafe { Image::at(module as usize) }.ok()).flatten()
    })
    .as_ref()
}

impl State {
    fn load(path: &Path, build: &str) -> Self {
        compatibility::read(path, MAX_STATE)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok())
            .filter(|state| state.build == build && state.sessions.len() <= MOST_SESSIONS)
            .unwrap_or_else(|| State { build: build.to_owned(), ..Self::default() })
    }

    fn record(&mut self, session: Session) {
        self.sessions.retain(|other| other.pid != session.pid);
        self.sessions.push(session);
        let excess = self.sessions.len().saturating_sub(MOST_SESSIONS);
        self.sessions.drain(..excess);
    }

    /// A second live instance is not an ended session. A normal exit, even
    /// before a window appears, breaks the sequence of failures.
    fn observe(&mut self, ended: bool, failed: bool) -> bool {
        if failed {
            self.crashes = self.crashes.saturating_add(1);
            if self.crashes >= 2 && !self.off {
                self.off = true;
                return true;
            }
        } else if ended {
            self.crashes = 0;
        }
        false
    }
}

/// Serialize state changes without waiting on another process under the
/// loader lock. Release the lock *before* any search or hook installation.
fn try_writer(path: &Path) -> Option<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
    fs::create_dir_all(path.parent()?).ok()?;
    // An exclusive handle per build, released even if preparation crashes.
    // Do not let another channel delay this one or accumulate lock files.
    fs::File::options().create(true).truncate(false).write(true)
        .share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path.with_extension("lock")).ok()
}

/// Looks at how the Phoenix processes ProtonnCord last ran in ended, and
/// decides what this one installs. Call once, before installing anything.
pub(crate) fn begin(phoenix: &Image, build: &str) -> Mode {
    let Ok(local) = crate::local_directory() else { return Mode::On };
    let path = Record::Guard.path(&local, build);
    let writer = try_writer(&path);
    let mut state = State::load(&path, build);
    let mut notes = Vec::new();
    if writer.is_some() {
        review(phoenix, &path, &mut state, &mut notes, &crash_directories());
    } else {
        notes.push("crash history is busy or unavailable, keeping existing restrictions".to_owned());
    }
    let mode = if state.off { Mode::Off } else { Mode::On };
    let session = Session {
        pid: std::process::id(),
        preparing: true,
        started: now(),
        phoenix: phoenix.base(),
        host: host_image().map_or((0, 0), |host| (host.base(), host.base() + host.build().2 as usize)),
        features: Vec::new(),
    };
    let mut guard = Guard { path, state, session, notes };
    if writer.is_some() {
        if mode == Mode::On {
            guard.state.record(guard.session.clone());
        }
        write(&mut guard);
    }
    *GUARD.lock().unwrap_or_else(PoisonError::into_inner) = Some(guard);
    mode
}

fn review(phoenix: &Image, path: &Path, state: &mut State, notes: &mut Vec<String>, crash_dirs: &[PathBuf]) {
    let mut crashed = false;
    let mut interrupted = false;
    let mut ended = false;
    let mut still_running = Vec::new();
    for session in std::mem::take(&mut state.sessions) {
        if session.pid != std::process::id() && is_running(session.pid) {
            still_running.push(session);
            continue;
        }
        ended = true;
        let Some(dump) = crash_dump(crash_dirs, &session) else {
            interrupted |= session.preparing;
            continue;
        };
        crashed = true;
        keep(path, &dump);
        let stack = fs::File::open(&dump).ok().and_then(dump::crashed_stack);
        let Some(stack) = stack else {
            notes.push("Discord crashed and its stack could not be read".to_owned());
            continue;
        };
        let (host, features) = implicated(phoenix, &session, &stack);
        if !features.is_empty() {
            let names = features.iter().cloned().collect::<Vec<_>>().join(", ");
            notes.push(format!("Discord crashed in {names}; turned off: {names}"));
            state.disabled.extend(features);
        } else if host {
            notes.push("Discord crashed in ProtonnCord, in no one feature; ProtonnCord turned itself off".to_owned());
            state.off = true;
        }
    }
    state.sessions = still_running;
    if interrupted {
        notes.push("the previous process stopped during startup preparation".to_owned());
    }
    if state.observe(ended, crashed || interrupted) {
        notes.push("ProtonnCord paused after two failed starts in a row".to_owned());
    }
}

/// Retry discovery after a crash without lifting any quarantines.
pub(crate) fn recovering() -> bool {
    GUARD.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|guard| guard.state.crashes > 0)
}

/// Why `feature` is not to be installed, if the guard has it off.
pub(crate) fn refused(feature: &str) -> Option<String> {
    let guard = GUARD.lock().unwrap_or_else(PoisonError::into_inner);
    let state = &guard.as_ref()?.state;
    if state.off {
        Some(ALL_OFF.to_owned())
    } else {
        state.disabled.contains(feature).then(|| format!("{feature} {FEATURE_OFF}"))
    }
}

/// Notes what `feature` changed in Phoenix, to recognize it on the stack
/// of a crash.
pub(crate) fn installed(phoenix: &Image, feature: &str, footprint: &Footprint) {
    let mut functions: Vec<(usize, usize)> = footprint
        .written
        .iter()
        .filter(|&&address| phoenix.is_code(address))
        .filter_map(|&address| phoenix.function(address))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    let mut detours: Vec<(usize, usize)> = host_image()
        .map(|host| {
            footprint
                .detours
                .iter()
                .filter_map(|&detour| host.function(detour))
                .map(|(start, end)| (start - host.base(), end - host.base()))
                .collect()
        })
        .unwrap_or_default();
    detours.sort_unstable();
    detours.dedup();
    if let Some(guard) = GUARD.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        guard.session.features.push(Feature { name: feature.to_owned(), functions, detours });
    }
}

/// Records this process with everything startup installed.
pub(crate) fn commit() {
    let mut guard = GUARD.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(guard) = guard.as_mut() else { return };
    if guard.session.preparing {
        finish(guard);
    }
}

fn finish(guard: &mut Guard) {
    let Some(_writer) = try_writer(&guard.path) else {
        guard.notes.push("could not update the crash history".to_owned());
        return;
    };
    // Another process may have started or quarantined a feature meanwhile.
    // Replace just this process's marker, never the other process's work.
    let mut current = State::load(&guard.path, &guard.state.build);
    current.off |= guard.state.off;
    current.disabled.append(&mut guard.state.disabled);
    let mut session = guard.session.clone();
    session.preparing = false;
    current.record(session);
    guard.state = current;
    if write(guard) {
        guard.session.preparing = false;
    }
}

/// Writes what the guard decided, and has off, to the log.
pub(crate) fn log(logger: &crate::Logger) {
    let guard = GUARD.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(guard) = guard.as_ref() else { return };
    for note in &guard.notes {
        logger.line("crash-guard", "WARN", note);
    }
    if guard.state.off {
        logger.line("crash-guard", "WARN", ALL_OFF);
    } else if !guard.state.disabled.is_empty() {
        let names = guard.state.disabled.iter().cloned().collect::<Vec<_>>().join(", ");
        logger.line("crash-guard", "WARN", &format!("off after Discord crashed in them: {names}"));
    }
}

fn write(guard: &mut Guard) -> bool {
    let Ok(bytes) = serde_json::to_vec(&guard.state) else { return false };
    if bytes.len() > MAX_STATE || compatibility::write(&guard.path, &bytes).is_err() {
        guard.notes.push("could not save the crash history".to_owned());
        return false;
    }
    true
}

/// Copies `dump` beside the guard's state at `state`, keeping the newest
/// [`KEPT_DUMPS`]: Phoenix deletes its dumps once it has sent them.
fn keep(state: &Path, dump: &Path) {
    let (Some(parent), Some(name)) = (state.parent(), dump.file_name()) else { return };
    if !dump.metadata().is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_KEPT_BYTES) {
        return;
    }
    let kept = parent.join("crashes");
    if fs::create_dir_all(&kept).is_err() || fs::copy(dump, kept.join(name)).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(&kept) else { return };
    let mut dumps: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "dmp"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    dumps.sort_unstable_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, old) in dumps.into_iter().skip(KEPT_DUMPS) {
        let _ = fs::remove_file(old);
    }
}

/// Where Phoenix keeps its crash dumps: `phoenix\crashes` beside the
/// `phoenix-<version>` folder it runs from, or `crashes` near it.
fn crash_directories() -> Vec<PathBuf> {
    let Ok(exe) = std::env::current_exe() else { return Vec::new() };
    let mut found = Vec::new();
    for ancestor in exe.ancestors().skip(1).take(3) {
        for candidate in [ancestor.join("phoenix").join("crashes"), ancestor.join("crashes")] {
            if candidate.is_dir() && !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }
    found
}

/// Phoenix's dump of `session`'s crash, if it crashed: `wer-<pid>-<ms>.dmp`
/// written after it started.
fn crash_dump(directories: &[PathBuf], session: &Session) -> Option<PathBuf> {
    let prefix = format!("wer-{}-", session.pid);
    directories.iter().find_map(|directory| {
        fs::read_dir(directory).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name();
            let at = name.to_str()?.strip_prefix(&prefix)?.strip_suffix(".dmp")?.parse::<u64>().ok()?;
            (at >= session.started).then(|| entry.path())
        })
    })
}

/// Whether ProtonnCord's host, and which features, are on the crashed
/// stack.
fn implicated(phoenix: &Image, session: &Session, stack: &[u64]) -> (bool, BTreeSet<String>) {
    let mut host = false;
    let mut features = BTreeSet::new();
    let (host_start, host_end) = session.host;
    let this_host = host_image();
    for &value in stack {
        let value = value as usize;
        if (host_start..host_end).contains(&value) {
            let rva = value - host_start;
            let returns = this_host.is_some_and(|image| returns_into(image, rva));
            if !returns {
                continue;
            }
            host = true;
            for feature in &session.features {
                if feature.detours.iter().any(|&(start, end)| (start..end).contains(&rva)) {
                    features.insert(feature.name.clone());
                }
            }
            continue;
        }
        for feature in &session.features {
            if feature.functions.iter().any(|&(start, end)| (start..end).contains(&value))
                && let Some(rva) = value.checked_sub(session.phoenix)
                && returns_into(phoenix, rva)
            {
                features.insert(feature.name.clone());
            }
        }
    }
    (host, features)
}

/// A previous process's addresses are untrusted, including the range in
/// the saved state. Read only through the current image's checked sections.
fn returns_into(image: &Image, rva: usize) -> bool {
    let Some(address) = image.base().checked_add(rva) else { return false };
    rva >= 8 && image.is_code(address - 8) && image.read(address - 8, 8).is_some_and(ends_in_call)
}

fn ends_in_call(before: &[u8]) -> bool {
    let at = |back: usize| before[8 - back];
    let modrm_is_call = |modrm: u8| modrm >> 3 & 7 == 2;
    // call rel32
    at(5) == 0xe8
        // call [rip+disp32], call [reg+disp32]
        || at(6) == 0xff && modrm_is_call(at(5)) && matches!(at(5) >> 6, 0 | 2)
        // call reg
        || at(2) == 0xff && modrm_is_call(at(1)) && at(1) >> 6 == 3
        // call [reg+disp8]
        || at(3) == 0xff && modrm_is_call(at(2)) && at(2) >> 6 == 1
        // call [reg+sib+disp8]
        || at(4) == 0xff && modrm_is_call(at(3)) && at(3) >> 6 == 1 && at(3) & 7 == 4
        // call [reg]
        || at(2) == 0xff && modrm_is_call(at(1)) && at(1) >> 6 == 0
}

fn is_running(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: queries only; the handle is closed before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut code = 0;
        let mut path = vec![0u16; 32_768];
        let mut length = path.len() as u32;
        let running = GetExitCodeProcess(process, &mut code) != 0
            && code == STILL_ACTIVE
            && QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut length) != 0;
        CloseHandle(process);
        // A process of another program may have been given the same ID.
        running
            && std::env::current_exe().is_ok_and(|exe| {
                String::from_utf16_lossy(&path[..length as usize]).eq_ignore_ascii_case(&exe.to_string_lossy())
            })
    }
}

mod dump;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_return_addresses() {
        // call rel32; call qword [rip+x]; call rax; call qword [rcx+8];
        // call qword [rsp+8]; call qword [rax]; and a plain mov.
        let cases: [(&[u8], bool); 7] = [
            (&[0xe8, 1, 2, 3, 4], true),
            (&[0xff, 0x15, 1, 2, 3, 4], true),
            (&[0xff, 0xd0], true),
            (&[0xff, 0x51, 0x08], true),
            (&[0xff, 0x54, 0x24, 0x08], true),
            (&[0xff, 0x10], true),
            (&[0x48, 0x89, 0xc1], false),
        ];
        for (code, expected) in cases {
            let mut bytes = vec![0x90u8; 16];
            bytes.extend_from_slice(code);
            bytes.extend_from_slice(&[0x90; 8]);
            let after = 16 + code.len();
            assert_eq!(ends_in_call(&bytes[after - 8..after]), expected, "{code:x?}");
        }
    }

    /// A minimal minidump: one thread whose stack holds `words` from `rsp`.
    fn minidump(rsp: u64, words: &[u64]) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x1000];
        let put32 = |bytes: &mut Vec<u8>, at: usize, value: u32| bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        let put64 = |bytes: &mut Vec<u8>, at: usize, value: u64| bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
        put32(&mut bytes, 0, 0x504d_444d);
        put32(&mut bytes, 8, 2);
        put32(&mut bytes, 12, 0x20);
        // Exception stream at 0x100, context at 0x400.
        put32(&mut bytes, 0x20, 6);
        put32(&mut bytes, 0x24, 168);
        put32(&mut bytes, 0x28, 0x100);
        put32(&mut bytes, 0x100, 7);
        put32(&mut bytes, 0x100 + 164, 0x400);
        put64(&mut bytes, 0x400 + 0x98, rsp);
        // Thread list at 0x200: thread 7, stack from rsp - 16 at 0x800.
        put32(&mut bytes, 0x2c, 3);
        put32(&mut bytes, 0x30, 52);
        put32(&mut bytes, 0x34, 0x200);
        put32(&mut bytes, 0x200, 1);
        put32(&mut bytes, 0x204, 7);
        put64(&mut bytes, 0x204 + 24, rsp - 16);
        put32(&mut bytes, 0x204 + 32, 16 + 8 * words.len() as u32);
        put32(&mut bytes, 0x204 + 36, 0x800);
        for (index, &word) in words.iter().enumerate() {
            put64(&mut bytes, 0x810 + index * 8, word);
        }
        bytes
    }

    #[test]
    fn reads_the_crashed_threads_stack_from_where_it_crashed() {
        let bytes = minidump(0x5000, &[1, 2, 3]);
        assert_eq!(dump::crashed_stack(std::io::Cursor::new(&bytes)), Some(vec![1, 2, 3]));
        assert_eq!(dump::crashed_stack(std::io::Cursor::new(&bytes[..0x10])), None);
    }

    #[test]
    fn tracks_failed_preparation_without_mistaking_a_quick_exit_for_a_crash() {
        let mut state = State::default();
        assert!(!state.observe(true, true));
        assert!(!state.observe(false, false));
        assert_eq!(state.crashes, 1);
        assert!(!state.observe(true, false));
        assert_eq!(state.crashes, 0);
        assert!(!state.observe(true, true));
        assert!(state.observe(true, true));
        assert!(state.off);
        state.crashes = u32::MAX;
        assert!(!state.observe(true, true));
        assert_eq!(state.crashes, u32::MAX);
    }

    #[test]
    fn rollback_preserves_restrictions_and_overlap_preserves_sibling_sessions() {
        let local = std::env::temp_dir().join(format!("pc-guard-overlap-{}", std::process::id()));
        let before = Record::Guard.path(&local, "earlier");
        let after = Record::Guard.path(&local, "newer");
        let mut guard = Guard {
            path: before.clone(),
            state: State { build: "earlier".into(), ..State::default() },
            session: Session { pid: 11, preparing: true, ..Session::default() },
            notes: Vec::new(),
        };
        guard.state.record(guard.session.clone());
        write(&mut guard);
        let mut sibling = State::load(&before, "earlier");
        assert!(sibling.sessions[0].preparing);
        sibling.record(Session { pid: 12, preparing: true, ..Session::default() });
        sibling.disabled.insert("Example".into());
        sibling.crashes = 1;
        compatibility::write(&before, &serde_json::to_vec(&sibling).unwrap()).unwrap();
        let busy = try_writer(&before).unwrap();
        finish(&mut guard);
        assert!(guard.session.preparing);
        assert!(State::load(&before, "earlier").sessions.iter().all(|s| s.preparing));
        drop(busy);
        guard.notes.clear();
        finish(&mut guard);
        assert!(!guard.session.preparing);
        assert!(guard.notes.is_empty());
        assert_eq!(guard.state.crashes, 1);
        assert_eq!(guard.state.sessions.len(), 2);
        assert!(guard.state.sessions.iter().any(|s| s.pid == 11 && !s.preparing));
        assert!(guard.state.sessions.iter().any(|s| s.pid == 12 && s.preparing));
        assert!(State::load(&before, "newer").disabled.is_empty());
        let mut fresh = State::load(&after, "newer");
        assert!(fresh.disabled.is_empty() && fresh.sessions.is_empty());
        fresh.off = true;
        compatibility::write(&after, &serde_json::to_vec(&fresh).unwrap()).unwrap();
        let rollback = State::load(&before, "earlier");
        assert!(!rollback.off);
        assert!(rollback.disabled.contains("Example"));
        assert!(State::load(&after, "newer").off);
        let writer = try_writer(&before).unwrap();
        assert!(try_writer(&before).is_none());
        assert!(try_writer(&after).is_some());
        drop(writer);
        assert!(try_writer(&before).is_some());
        assert!(!before.with_extension("lock").exists());
        fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn reads_only_the_needed_ranges_and_rejects_bad_dumps_and_saved_ranges() {
        use std::io::Cursor;
        let mut bytes = minidump(0x5000, &[17, 18]);
        for end in [0, 31, 48, 167, 511, 0x810] {
            assert_eq!(dump::crashed_stack(Cursor::new(&bytes[..end])), None);
        }
        // Memory64 stream instead of a thread list. The first descriptor is
        // unrelated. The second points at a region that includes the stack.
        bytes[0x2c..0x30].copy_from_slice(&9u32.to_le_bytes());
        bytes[0x200..0x208].copy_from_slice(&2u64.to_le_bytes());
        bytes[0x208..0x210].copy_from_slice(&0x800u64.to_le_bytes());
        bytes[0x210..0x218].copy_from_slice(&0x3000u64.to_le_bytes());
        bytes[0x218..0x220].copy_from_slice(&16u64.to_le_bytes());
        bytes[0x220..0x228].copy_from_slice(&0x5000u64.to_le_bytes());
        bytes[0x228..0x230].copy_from_slice(&16u64.to_le_bytes());
        assert_eq!(dump::crashed_stack(Cursor::new(&bytes)), Some(vec![17, 18]));
        bytes[0x218..0x220].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(dump::crashed_stack(Cursor::new(&bytes)), None);
        bytes[0x30..0x34].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(dump::crashed_stack(Cursor::new(&bytes)), None);

        let image = Image::main_module().unwrap();
        assert!(!returns_into(&image, usize::MAX));
        assert!(!returns_into(&image, 0));
        let session = Session { host: (0, usize::MAX), ..Session::default() };
        assert_eq!(implicated(&image, &session, &[u64::MAX - 1]), (false, BTreeSet::new()));
    }

    #[test]
    fn two_losses_before_discord_starts_pause_only_this_build() {
        let image = Image::main_module().unwrap();
        let mut state = State::default();
        let mut notes = Vec::new();
        for (preparing, count) in [(true, 1), (false, 0), (true, 1), (true, 2)] {
            state.record(Session { pid: std::process::id(), preparing, ..Session::default() });
            review(&image, Path::new("unused"), &mut state, &mut notes, &[]);
            assert!(state.sessions.is_empty());
            assert_eq!(state.crashes, count);
            assert_eq!(state.off, count == 2);
        }
    }

    #[test]
    fn an_unreadable_dump_cannot_change_discords_own_recovery_state() {
        let local = std::env::temp_dir().join(format!("pc-guard-recovery-{}", std::process::id()));
        let crashes = local.join("phoenix/crashes");
        fs::create_dir_all(&crashes).unwrap();
        let boot = local.join("phoenix/boot-state");
        let original = br#"{"schema":55,"attempts":2,"started_at":5}"#;
        fs::write(&boot, original).unwrap();
        let pid = std::process::id();
        fs::write(crashes.join(format!("wer-{pid}-1000.dmp")), b"partial").unwrap();
        let mut state = State { crashes: 1, ..State::default() };
        state.record(Session { pid, started: 990, ..Session::default() });
        let image = Image::main_module().unwrap();
        review(&image, &local.join("state/guard.json"), &mut state, &mut Vec::new(), &[crashes]);
        assert!(state.off);
        assert_eq!(fs::read(boot).unwrap(), original);
        fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn keeps_the_newest_dumps() {
        let directory = std::env::temp_dir().join(format!("protoncord-kept-dumps-{}", std::process::id()));
        let crashes = directory.join("phoenix-crashes");
        fs::create_dir_all(&crashes).unwrap();
        let state = directory.join("state").join("crash-guard.json");
        for n in 0..KEPT_DUMPS + 2 {
            let dump = crashes.join(format!("wer-{n}-0.dmp"));
            fs::write(&dump, [n as u8]).unwrap();
            keep(&state, &dump);
            // Modification times must differ to order the copies.
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let kept = directory.join("state").join("crashes");
        let mut names: Vec<String> = fs::read_dir(&kept)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["wer-2-0.dmp", "wer-3-0.dmp", "wer-4-0.dmp"]);
        assert_eq!(fs::read(kept.join("wer-4-0.dmp")).unwrap(), [4]);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn implicates_the_feature_whose_detour_is_on_the_stack() {
        let host = host_image().expect("this test's own image");
        let phoenix = Image::main_module().unwrap();
        // A return address inside this very test's module: the call to
        // `implicated` below returns somewhere after a call instruction.
        let detour = host.function(implicates_the_feature_whose_detour_is_on_the_stack as *const () as usize).unwrap();
        let (start, end) = (detour.0 - host.base(), detour.1 - host.base());
        let returns = (detour.0 + 8..detour.1).find(|&address| returns_into(host, address - host.base()));
        let returns = returns.expect("a call in this test");
        let session = Session {
            pid: 1,
            preparing: false,
            started: 0,
            phoenix: phoenix.base(),
            host: (host.base(), host.base() + host.build().2 as usize),
            features: vec![
                Feature { name: "Guilty".into(), functions: Vec::new(), detours: vec![(start, end)] },
                Feature { name: "Innocent".into(), functions: Vec::new(), detours: vec![(0, 1)] },
            ],
        };
        let (on_stack, features) = implicated(&phoenix, &session, &[0, returns as u64, 42]);
        assert!(on_stack);
        assert_eq!(features.into_iter().collect::<Vec<_>>(), ["Guilty"]);
        let (on_stack, features) = implicated(&phoenix, &session, &[0, 42]);
        assert!(!on_stack && features.is_empty());
    }
}
