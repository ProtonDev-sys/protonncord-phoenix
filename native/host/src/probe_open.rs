//! The open probe (`PROTONCORD_PROBE_OPEN`): reports what Phoenix asks the
//! shell to open and refuses it, so a posted test click can never start the
//! desktop's browser. A media server URL is described by its shape only: the
//! token in its path is never logged.

use crate::log;

/// The wide string at `pointer`, at most 2048 units.
unsafe fn wide(pointer: *const u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: the shell's arguments are NUL-terminated.
    unsafe {
        while length < 2048 && *pointer.add(length) != 0 {
            length += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(pointer, length))
    }
}

/// A target without anything secret: scheme, host, how many path segments
/// and the last one.
fn describe(target: &str) -> String {
    let Some((scheme, rest)) = target.split_once("://") else {
        return format!("{:?}", target.chars().take(80).collect::<String>());
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let mut parts = rest.split('/');
    let host = parts.next().unwrap_or("");
    let segments: Vec<&str> = parts.collect();
    let loopback = host.starts_with("127.0.0.1");
    format!(
        "{scheme}://{} ({} path segments, last {:?})",
        if loopback { "<media server>" } else { host },
        segments.len(),
        segments.last().map(|last| last.chars().take(60).collect::<String>()).unwrap_or_default()
    )
}

/// Logs an open that was refused, by its shape only.
pub(crate) fn report(verb: &str, target: &str) {
    log(
        "probe",
        "INFO",
        &format!("shell open refused: {verb:?} {} from {}", describe(target), crate::probe::backtrace()),
    );
}

unsafe extern "system" fn execute_detour(_: isize, verb: *const u16, file: *const u16, _: *const u16, _: *const u16, _: i32) -> isize {
    // SAFETY: the caller's NUL-terminated strings.
    let _ = std::panic::catch_unwind(|| unsafe { report(&wide(verb), &wide(file)) });
    // Above 32 means success.
    42
}

unsafe extern "system" fn execute_ex_detour(info: *mut u8) -> i32 {
    let _ = std::panic::catch_unwind(|| {
        if info.is_null() {
            return;
        }
        // SAFETY: SHELLEXECUTEINFOW keeps lpVerb at 16, lpFile at 24 and
        // hInstApp at 56.
        unsafe {
            report(&wide(*(info.add(16) as *const *const u16)), &wide(*(info.add(24) as *const *const u16)));
            *(info.add(56) as *mut isize) = 42;
        }
    });
    1
}

pub fn install() {
    if std::env::var_os("PROTONCORD_PROBE_OPEN").is_none() {
        return;
    }
    let Ok(image) = protoncord_hook::Image::main_module() else {
        return;
    };
    for (name, detour) in [
        ("ShellExecuteW", execute_detour as *const () as usize),
        ("ShellExecuteExW", execute_ex_detour as *const () as usize),
    ] {
        let Some(slot) = image.find_import("shell32.dll", name) else {
            log("probe", "ERROR", &format!("Phoenix does not import {name}"));
            continue;
        };
        // SAFETY: replaces an import slot with a function of the same
        // signature.
        if let Err(error) = unsafe { image.patch(slot, &detour.to_le_bytes()) } {
            log("probe", "ERROR", &format!("cannot hook {name}: {error}"));
        }
    }
}
