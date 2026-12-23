//! Where the time and memory ProtonnCord adds to a start go, for the log.
//!
//! Everything up to Phoenix's entry point runs on its main thread, so each
//! millisecond here is one the window comes later. Nothing of Phoenix runs
//! meanwhile, so the memory is ProtonnCord's too.

use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The steps passed so far, in order, when, and the process's private
/// memory then, in bytes.
static STEPS: Mutex<Vec<(&str, Instant, usize)>> = Mutex::new(Vec::new());
/// How long each check and each install took.
static PARTS: Mutex<Vec<(&str, &str, Duration)>> = Mutex::new(Vec::new());
/// How many of the slowest parts of a kind the log names.
const NAMED: usize = 6;

/// Notes that the start reached `step`.
pub(crate) fn step(step: &'static str) {
    STEPS.lock().unwrap_or_else(PoisonError::into_inner).push((step, Instant::now(), private_memory()));
}

/// The memory committed for this process alone, in bytes.
fn private_memory() -> usize {
    use windows_sys::Win32::System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    };
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: plain data, for which all zeroes is a value.
    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    counters.cb = size;
    // SAFETY: the counters are writable and as large as is said.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), size) };
    counters.PrivateUsage
}

/// Runs `work`, noting how long this part of the start took. `kind` is
/// what it was: a check or an install.
pub(crate) fn part<T>(kind: &'static str, name: &'static str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = work();
    let took = start.elapsed();
    PARTS.lock().unwrap_or_else(PoisonError::into_inner).push((kind, name, took));
    result
}

fn ms(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1000.0)
}

/// How long ago Windows created this process.
fn age() -> Option<Duration> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{SystemInformation::GetSystemTimePreciseAsFileTime, Threading::{GetCurrentProcess, GetProcessTimes}},
    };
    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 5];
    let [created, exited, kernel, user, now] = &mut times;
    // SAFETY: the five outputs are writable.
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) == 0 {
            return None;
        }
        GetSystemTimePreciseAsFileTime(now);
    }
    let ticks = |time: &FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Some(Duration::from_nanos(ticks(now).checked_sub(ticks(created))? * 100))
}

/// The steps as one line, and the slowest parts of each kind.
pub(crate) fn lines() -> Vec<String> {
    let steps = STEPS.lock().unwrap_or_else(PoisonError::into_inner);
    let parts = PARTS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut lines = Vec::new();
    if let (Some(&(_, first, _)), Some(age)) = (steps.first(), age()) {
        // The process was created this long before the first step.
        let mut line = format!("{} ms from the process to the host", ms(age.saturating_sub(first.elapsed())));
        for pair in steps.windows(2) {
            line += &format!(", {} {}", pair[1].0, ms(pair[1].1.duration_since(pair[0].1)));
        }
        lines.push(line);
        let mut line = String::from("memory in KB:");
        for pair in steps.windows(2) {
            line += &format!(" {} {:+}", pair[1].0, (pair[1].2 as i64 - pair[0].2 as i64) / 1024);
        }
        lines.push(line);
    }
    for kind in ["check", "install"] {
        let mut own: Vec<_> = parts.iter().filter(|(of, ..)| *of == kind).collect();
        if own.is_empty() {
            continue;
        }
        own.sort_by_key(|(.., took)| std::cmp::Reverse(*took));
        let slowest: Vec<_> = own.iter().take(NAMED).map(|(_, name, took)| format!("{name} {}", ms(*took))).collect();
        lines.push(format!("slowest to {kind}, in ms: {}", slowest.join(", ")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_names_the_steps_in_order_and_the_slowest_parts() {
        step("one");
        step("two");
        step("three");
        assert_eq!(part("check", "counted", || 7), 7);
        // Slower than any other test's, on a PC however busy.
        for (name, hours) in [("quick", 1), ("slow", 2)] {
            PARTS.lock().unwrap().push(("install", name, Duration::from_secs(hours * 60 * 60)));
        }
        let lines = lines();
        assert!(lines[0].contains("ms from the process to the host, two "), "{}", lines[0]);
        assert!(lines[0].find("two").unwrap() < lines[0].find("three").unwrap());
        let installs = lines.iter().find(|line| line.starts_with("slowest to install")).unwrap();
        assert!(installs.find("slow ").unwrap() < installs.find("quick ").unwrap(), "{installs}");
    }
}
