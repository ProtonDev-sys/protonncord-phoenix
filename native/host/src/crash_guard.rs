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
//! Both hold until Discord or ProtonnCord changes build, which may fix it:
//! the build key covers both. When the guard acts on a crash it also takes
//! back the start Phoenix counted against it, so that Phoenix does not fall
//! back to the Electron client for a crash ProtonnCord has already dealt
//! with. A crash with ProtonnCord nowhere on the stack and none before it is
//! Discord's own, and is left to Phoenix.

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
const ALL_OFF: &str = "ProtonnCord turned itself off because Discord crashed twice in a row with it running. \
It comes back on after the next Discord or ProtonnCord update.";
/// The most Phoenix processes remembered at once (a second instance starts
/// while the first runs).
const MOST_SESSIONS: usize = 8;
/// How many crash dumps the guard keeps a copy of.
const KEPT_DUMPS: usize = 3;
/// How much of the crashed thread's stack is read, from where it crashed.
const STACK_READ: usize = 1 << 20;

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
    /// How many starts in a row found that Discord had crashed.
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

/// Looks at how the Phoenix processes ProtonnCord last ran in ended, and
/// decides what this one installs. Call once, before installing anything.
pub(crate) fn begin(phoenix: &Image, build: &str) -> Mode {
    let Some(path) = crate::local_directory().ok().map(|local| local.join("state").join("crash-guard.json")) else {
        return Mode::On;
    };
    let mut state = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok())
        .filter(|state| state.build == build)
        .unwrap_or_else(|| State { build: build.to_owned(), ..State::default() });
    let mut notes = Vec::new();
    let crash_dirs = crash_directories();
    let mut crashed = false;
    let mut ended = false;
    let mut acted = false;
    let mut still_running = Vec::new();
    for session in std::mem::take(&mut state.sessions) {
        if session.pid != std::process::id() && is_running(session.pid) {
            still_running.push(session);
            continue;
        }
        ended = true;
        let Some(dump) = crash_dump(&crash_dirs, &session) else {
            continue;
        };
        crashed = true;
        keep(&path, &dump);
        let stack = fs::read(&dump).ok().and_then(|bytes| dump::crashed_stack(&bytes));
        let Some(stack) = stack else {
            notes.push(format!("Discord crashed ({}) and its stack could not be read", dump.display()));
            continue;
        };
        let (host, features) = implicated(phoenix, &session, &stack);
        if !features.is_empty() {
            let names = features.iter().cloned().collect::<Vec<_>>().join(", ");
            notes.push(format!("Discord crashed in {names}; turned off: {names}"));
            state.disabled.extend(features);
            acted = true;
        } else if host {
            notes.push("Discord crashed in ProtonnCord, in no one feature; ProtonnCord turned itself off".to_owned());
            state.off = true;
            acted = true;
        }
    }
    state.sessions = still_running;
    if crashed {
        state.crashes += 1;
        if state.crashes >= 2 && !state.off {
            notes.push(format!(
                "Discord crashed at {} starts in a row with ProtonnCord running; ProtonnCord turned itself off",
                state.crashes
            ));
            state.off = true;
            acted = true;
        }
    } else if ended {
        state.crashes = 0;
    }
    if acted {
        // Phoenix counted the start that crashed; ProtonnCord has dealt with
        // it, so this start should not be the one that tips Phoenix over to
        // the Electron client.
        for directory in &crash_dirs {
            if let Some(data) = directory.parent()
                && take_back_a_start(&data.join("boot-state"))
            {
                notes.push("took back the unstable start Phoenix counted for that crash".to_owned());
            }
        }
    }
    let mode = if state.off { Mode::Off } else { Mode::On };
    let session = Session {
        pid: std::process::id(),
        started: now(),
        phoenix: phoenix.base(),
        host: host_image().map_or((0, 0), |host| (host.base(), host.base() + host.build().2 as usize)),
        features: Vec::new(),
    };
    let mut guard = Guard { path, state, session, notes };
    // Recorded now as well as when startup ends, so that a crash while
    // installing is still found.
    if mode == Mode::On {
        guard.state.sessions.push(guard.session.clone());
    }
    write(&guard);
    *GUARD.lock().unwrap_or_else(PoisonError::into_inner) = Some(guard);
    mode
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
    let pid = guard.session.pid;
    guard.state.sessions.retain(|session| session.pid != pid);
    guard.state.sessions.push(guard.session.clone());
    let excess = guard.state.sessions.len().saturating_sub(MOST_SESSIONS);
    guard.state.sessions.drain(..excess);
    write(guard);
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

fn write(guard: &Guard) {
    let Ok(bytes) = serde_json::to_vec_pretty(&guard.state) else { return };
    if let Some(parent) = guard.path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let temporary = guard.path.with_extension("json.new");
    if fs::write(&temporary, bytes).is_ok() {
        let _ = fs::rename(&temporary, &guard.path);
    }
}

/// Copies `dump` beside the guard's state at `state`, keeping the newest
/// [`KEPT_DUMPS`]: Phoenix deletes its dumps once it has sent them.
fn keep(state: &Path, dump: &Path) {
    let (Some(parent), Some(name)) = (state.parent(), dump.file_name()) else { return };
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
    dumps.sort_unstable_by(|a, b| b.0.cmp(&a.0));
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
    let phoenix_end = phoenix.base() + phoenix.build().2 as usize;
    for &value in stack {
        let value = value as usize;
        if (host_start..host_end).contains(&value) {
            let rva = value - host_start;
            let returns = this_host.is_some_and(|image| returns_into(image.base() + rva, image.base(), image.base() + (host_end - host_start)));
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
            if feature.functions.iter().any(|&(start, end)| (start..end).contains(&value)) {
                let here = value.wrapping_sub(session.phoenix).wrapping_add(phoenix.base());
                if returns_into(here, phoenix.base(), phoenix_end) {
                    features.insert(feature.name.clone());
                }
            }
        }
    }
    (host, features)
}

/// Whether the code before `address`, in a module mapped at
/// `[start, end)`, ends in a call: whether `address` is a return address.
fn returns_into(address: usize, start: usize, end: usize) -> bool {
    if address < start + 8 || address >= end {
        return false;
    }
    // SAFETY: the 8 bytes before `address` lie inside a mapped module.
    let before = unsafe { std::slice::from_raw_parts((address - 8) as *const u8, 8) };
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

/// Takes one off the count of unstable starts in Phoenix's boot state
/// (`{"attempts": n, ...}`), if it has one. Returns whether it did.
fn take_back_a_start(path: &Path) -> bool {
    let Some(mut state) = fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return false;
    };
    let Some(attempts) = state.get("attempts").and_then(serde_json::Value::as_u64).filter(|&attempts| attempts > 0)
    else {
        return false;
    };
    state["attempts"] = (attempts - 1).into();
    let Ok(bytes) = serde_json::to_vec(&state) else { return false };
    let temporary = path.with_extension("protonncord");
    if fs::write(&temporary, bytes).is_ok() && fs::rename(&temporary, path).is_ok() {
        return true;
    }
    let _ = fs::remove_file(&temporary);
    false
}

/// Reads the stack of the thread that crashed out of a minidump.
mod dump {
    const SIGNATURE: u32 = 0x504d_444d; // "MDMP"
    const THREAD_LIST: u32 = 3;
    const MEMORY_LIST: u32 = 5;
    const EXCEPTION: u32 = 6;
    const MEMORY64_LIST: u32 = 9;
    /// Where `Rsp` is in an x64 `CONTEXT`.
    const CONTEXT_RSP: usize = 0x98;

    fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    }

    fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
    }

    fn stream(bytes: &[u8], kind: u32) -> Option<(usize, usize)> {
        if u32_at(bytes, 0)? != SIGNATURE {
            return None;
        }
        let count = u32_at(bytes, 8)? as usize;
        let directory = u32_at(bytes, 12)? as usize;
        (0..count.min(4096)).find_map(|index| {
            let entry = directory + index * 12;
            (u32_at(bytes, entry)? == kind).then_some((u32_at(bytes, entry + 8)? as usize, u32_at(bytes, entry + 4)? as usize))
        })
    }

    /// The memory captured at `address`, and from where.
    fn memory(bytes: &[u8], address: u64) -> Option<(u64, &[u8])> {
        if let Some((at, _)) = stream(bytes, MEMORY_LIST) {
            let count = u32_at(bytes, at)? as usize;
            for index in 0..count.min(1 << 20) {
                let descriptor = at + 4 + index * 16;
                let (start, size, rva) =
                    (u64_at(bytes, descriptor)?, u32_at(bytes, descriptor + 8)? as usize, u32_at(bytes, descriptor + 12)? as usize);
                if (start..start + size as u64).contains(&address) {
                    return Some((start, bytes.get(rva..rva + size)?));
                }
            }
        }
        let (at, _) = stream(bytes, MEMORY64_LIST)?;
        let count = u64_at(bytes, at)? as usize;
        let mut rva = u64_at(bytes, at + 8)? as usize;
        for index in 0..count.min(1 << 20) {
            let descriptor = at + 16 + index * 16;
            let (start, size) = (u64_at(bytes, descriptor)?, u64_at(bytes, descriptor + 8)? as usize);
            if (start..start + size as u64).contains(&address) {
                return Some((start, bytes.get(rva..rva + size)?));
            }
            rva += size;
        }
        None
    }

    /// The words on the stack of the thread that crashed, from where it
    /// crashed upwards.
    pub(super) fn crashed_stack(bytes: &[u8]) -> Option<Vec<u64>> {
        let (exception, _) = stream(bytes, EXCEPTION)?;
        let thread = u32_at(bytes, exception)?;
        // ThreadId, alignment, a 152-byte MINIDUMP_EXCEPTION, then the
        // context's location.
        let context = u32_at(bytes, exception + 164)? as usize;
        let rsp = u64_at(bytes, context + CONTEXT_RSP)?;
        // The thread's own stack, if the thread list holds it.
        let (threads, _) = stream(bytes, THREAD_LIST)?;
        let count = u32_at(bytes, threads)? as usize;
        let own = (0..count.min(1 << 16)).find_map(|index| {
            let entry = threads + 4 + index * 48;
            if u32_at(bytes, entry)? != thread {
                return None;
            }
            let start = u64_at(bytes, entry + 24)?;
            let (size, rva) = (u32_at(bytes, entry + 32)? as usize, u32_at(bytes, entry + 36)? as usize);
            if rva == 0 || !(start..start + size as u64).contains(&rsp) {
                return None;
            }
            Some((start, bytes.get(rva..rva + size)?))
        });
        let (start, stack) = own.or_else(|| memory(bytes, rsp))?;
        let from = ((rsp - start) as usize) & !7;
        let to = stack.len().min(from + super::STACK_READ);
        Some(stack.get(from..to)?.chunks_exact(8).map(|word| u64::from_le_bytes(word.try_into().unwrap())).collect())
    }
}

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
            let start = bytes.as_ptr() as usize;
            let after = start + 16 + code.len();
            assert_eq!(returns_into(after, start, start + bytes.len()), expected, "{code:x?}");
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
        assert_eq!(dump::crashed_stack(&bytes), Some(vec![1, 2, 3]));
        assert_eq!(dump::crashed_stack(&bytes[..0x10]), None);
    }

    #[test]
    fn takes_back_one_start() {
        let directory = std::env::temp_dir().join(format!("protoncord-boot-state-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("boot-state");
        fs::write(&path, br#"{"schema":1,"version":"2.0.1","attempts":2,"started_at":5}"#).unwrap();
        assert!(take_back_a_start(&path));
        let state: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(state["attempts"], 1);
        assert_eq!(state["version"], "2.0.1");
        fs::write(&path, br#"{"attempts":0}"#).unwrap();
        assert!(!take_back_a_start(&path));
        assert_eq!(fs::read(&path).unwrap(), br#"{"attempts":0}"#);
        fs::remove_dir_all(&directory).unwrap();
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
        let returns = (detour.0 + 8..detour.1).find(|&address| returns_into(address, host.base(), host.base() + host.build().2 as usize));
        let returns = returns.expect("a call in this test");
        let session = Session {
            pid: 1,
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
