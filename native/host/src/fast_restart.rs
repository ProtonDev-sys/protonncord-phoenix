//! Accelerates Phoenix's `Ctrl+R` restart by intercepting GPUI's slow
//! PowerShell restart helper (`CreateProcessW` with `ZED_RESTART_PID` and
//! `ZED_RESTART_EXECUTABLE` in the child environment) and handing it directly
//! to `protoncordw --fast-restart`.
//!
//! Instead of spawning PowerShell (~1 s) to poll `Get-Process` every 100 ms
//! and bounce back through IFEO, `protoncordw --fast-restart` opens a kernel
//! wait handle on the exiting Phoenix PID (zero polling), overlaps creating
//! the replacement Phoenix process (suspended + host DLL queued + IFEO
//! bypassed) with the old process's shutdown, and resumes it the instant the
//! old process exits.

use protoncord_hook::Image;
use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    path::{Path, PathBuf},
    ptr::null,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, GetCurrentProcessId, PROCESS_INFORMATION,
    STARTUPINFOW,
};

type CreateProcessWFn = unsafe extern "system" fn(
    *const u16,
    *mut u16,
    *const c_void,
    *const c_void,
    i32,
    u32,
    *const c_void,
    *const u16,
    *const STARTUPINFOW,
    *mut PROCESS_INFORMATION,
) -> i32;

static ORIGINAL_CREATE_PROCESS_W: AtomicUsize = AtomicUsize::new(0);

/// Redirects Phoenix's `kernel32.dll!CreateProcessW` IAT import to intercept
/// GPUI's self-restart helper.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs.
pub(crate) unsafe fn install(image: &Image) -> Result<(), String> {
    let slot = image
        .find_import("kernel32.dll", "CreateProcessW")
        .ok_or("Phoenix does not import CreateProcessW")?;
    let current = image.read_usize(slot).ok_or("unreadable CreateProcessW import")?;
    ORIGINAL_CREATE_PROCESS_W.store(current, Ordering::Release);
    let detour = create_process_w_detour as CreateProcessWFn as usize;
    // SAFETY: replaces an IAT slot with a function of the exact same Win32
    // signature before Phoenix's entry point runs.
    unsafe { image.patch(slot, &detour.to_le_bytes()) }
}

unsafe extern "system" fn create_process_w_detour(
    application_name: *const u16,
    command_line: *mut u16,
    process_attributes: *const c_void,
    thread_attributes: *const c_void,
    inherit_handles: i32,
    creation_flags: u32,
    environment: *const c_void,
    current_directory: *const u16,
    startup_info: *const STARTUPINFOW,
    process_information: *mut PROCESS_INFORMATION,
) -> i32 {
    let original_addr = ORIGINAL_CREATE_PROCESS_W.load(Ordering::Acquire);
    // SAFETY: `ORIGINAL_CREATE_PROCESS_W` was populated from the IAT slot.
    let original: CreateProcessWFn = unsafe { std::mem::transmute(original_addr) };

    // Fast path (~50 ns): only inspect calls that supply a Unicode environment
    // block (Rust's `std::process::Command` always sets this when `.env(...)`
    // is used, which GPUI's restart helper does for `ZED_RESTART_*`).
    if (creation_flags & CREATE_UNICODE_ENVIRONMENT) != 0
        && !environment.is_null()
        && !process_information.is_null()
    {
        let accelerated = std::panic::catch_unwind(|| {
            // SAFETY: `environment` is a NUL-NUL terminated UTF-16 block
            // supplied to `CreateProcessW` with `CREATE_UNICODE_ENVIRONMENT`.
            let block = unsafe { read_unicode_env_block(environment.cast::<u16>()) };
            let request = parse_restart_request(&block)?;
            let current_pid = unsafe { GetCurrentProcessId() };
            if request.pid != current_pid {
                return None;
            }
            let (launcher, host_spec) = locate_launcher()?;
            let clean_env = strip_restart_vars(&block);
            let launcher_wide = wide_path(&launcher);
            let mut cmd_wide = wide_str(&build_command_line(
                &launcher,
                request.pid,
                &host_spec,
                &request.executable,
                request.arguments.as_deref(),
            ));
            let mut startup: STARTUPINFOW = unsafe { zeroed() };
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            // SAFETY: all pointers are valid, NUL-terminated, and live across
            // the call; `process_information` is non-null from the caller.
            let ok = unsafe {
                original(
                    launcher_wide.as_ptr(),
                    cmd_wide.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                    clean_env.as_ptr().cast(),
                    null(),
                    &startup,
                    process_information,
                )
            };
            if ok != 0 {
                crate::log(
                    "restart",
                    "INFO",
                    &format!(
                        "accelerated Ctrl+R via native launcher ({})",
                        launcher.display()
                    ),
                );
                Some(ok)
            } else {
                None
            }
        });
        if let Ok(Some(result)) = accelerated {
            return result;
        }
    }

    // SAFETY: forward verbatim to original `CreateProcessW`.
    unsafe {
        original(
            application_name,
            command_line,
            process_attributes,
            thread_attributes,
            inherit_handles,
            creation_flags,
            environment,
            current_directory,
            startup_info,
            process_information,
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RestartRequest {
    pid: u32,
    executable: String,
    arguments: Option<String>,
}

/// Reads a UTF-16 double-NUL-terminated environment block up to a safe cap.
///
/// # Safety
/// `ptr` must point to a valid UTF-16 double-NUL-terminated Windows environment
/// block.
unsafe fn read_unicode_env_block(ptr: *const u16) -> Vec<u16> {
    const MAX_UNITS: usize = 256 * 1024;
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < MAX_UNITS {
        // SAFETY: walking a valid environment block until the terminating
        // empty entry (`0` immediately after a string's terminating `0`).
        let first = unsafe { *ptr.add(offset) };
        if first == 0 {
            out.push(0);
            break;
        }
        while offset < MAX_UNITS {
            let unit = unsafe { *ptr.add(offset) };
            out.push(unit);
            offset += 1;
            if unit == 0 {
                break;
            }
        }
    }
    if out.last() != Some(&0) {
        out.push(0);
    }
    if out.len() < 2 || out[out.len() - 2] != 0 {
        out.push(0);
    }
    out
}

fn iter_env_entries(block: &[u16]) -> impl Iterator<Item = &[u16]> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        if pos >= block.len() || block[pos] == 0 {
            return None;
        }
        let start = pos;
        while pos < block.len() && block[pos] != 0 {
            pos += 1;
        }
        let entry = &block[start..pos];
        if pos < block.len() {
            pos += 1;
        }
        Some(entry)
    })
}

fn split_env_entry(entry: &[u16]) -> Option<(&[u16], &[u16])> {
    let eq = entry.iter().position(|&unit| unit == b'=' as u16)?;
    (eq > 0).then(|| (&entry[..eq], &entry[eq + 1..]))
}

fn eq_ascii_wide(wide: &[u16], ascii: &str) -> bool {
    wide.len() == ascii.len()
        && wide
            .iter()
            .zip(ascii.bytes())
            .all(|(&unit, byte)| unit <= 0x7f && (unit as u8).eq_ignore_ascii_case(&byte))
}

fn parse_restart_request(block: &[u16]) -> Option<RestartRequest> {
    let mut pid: Option<u32> = None;
    let mut executable: Option<String> = None;
    let mut arguments: Option<String> = None;
    for entry in iter_env_entries(block) {
        let Some((key, value)) = split_env_entry(entry) else {
            continue;
        };
        if eq_ascii_wide(key, "ZED_RESTART_PID") {
            let text = String::from_utf16_lossy(value);
            pid = text.trim().parse::<u32>().ok();
        } else if eq_ascii_wide(key, "ZED_RESTART_EXECUTABLE") {
            let text = String::from_utf16_lossy(value);
            if !text.is_empty() {
                executable = Some(text);
            }
        } else if eq_ascii_wide(key, "ZED_RESTART_ARGUMENTS") {
            let text = String::from_utf16_lossy(value);
            if !text.is_empty() {
                arguments = Some(text);
            }
        }
    }
    Some(RestartRequest {
        pid: pid?,
        executable: executable?,
        arguments,
    })
}

fn strip_restart_vars(block: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(block.len());
    for entry in iter_env_entries(block) {
        if let Some((key, _)) = split_env_entry(entry)
            && (eq_ascii_wide(key, "ZED_RESTART_PID")
                || eq_ascii_wide(key, "ZED_RESTART_EXECUTABLE")
                || eq_ascii_wide(key, "ZED_RESTART_ARGUMENTS")
                || eq_ascii_wide(key, "PROTONCORD_IFEO_ROUTED"))
        {
            continue;
        }
        out.extend_from_slice(entry);
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

/// Locates `(protoncordw.exe, host_or_current)` for native fast restart.
fn locate_launcher() -> Option<(PathBuf, PathBuf)> {
    let module = crate::module_path()?;
    // Installed layout: `<LOCALAPPDATA>\ProtonnCord\runtime\<digest>\protoncord_phoenix_host.dll`
    // with launcher at `runtime\route\protoncordw.exe` and active pointer at `runtime\current`.
    if let Ok(local) = crate::local_directory() {
        let runtime = local.join("runtime");
        let route_launcher = runtime.join("route").join("protoncordw.exe");
        let current = runtime.join("current");
        if module.starts_with(&runtime) && route_launcher.is_file() && current.is_file() {
            return Some((route_launcher, current));
        }
    }
    // Portable / dev / test layout: `protoncordw.exe` or `protoncord.exe` beside the host DLL.
    for name in ["protoncordw.exe", "protoncord.exe"] {
        let beside = module.with_file_name(name);
        if beside.is_file() {
            return Some((beside, module));
        }
    }
    None
}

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

fn build_command_line(
    launcher: &Path,
    pid: u32,
    host_spec: &Path,
    executable: &str,
    arguments: Option<&str>,
) -> String {
    let mut line = String::new();
    quote(&launcher.to_string_lossy(), &mut line);
    line.push_str(" --fast-restart ");
    line.push_str(&pid.to_string());
    line.push(' ');
    quote(&host_spec.to_string_lossy(), &mut line);
    line.push(' ');
    quote(executable, &mut line);
    if let Some(args) = arguments
        && !args.trim().is_empty()
    {
        line.push_str(" --raw-args ");
        quote(args, &mut line);
    }
    line
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_block(entries: &[&str]) -> Vec<u16> {
        let mut out = Vec::new();
        for entry in entries {
            out.extend(entry.encode_utf16());
            out.push(0);
        }
        out.push(0);
        out
    }

    #[test]
    fn parses_gpui_restart_env_and_strips_restart_vars() {
        let block = make_block(&[
            "PATH=C:\\Windows",
            "ZED_RESTART_PID=4242",
            "ZED_RESTART_EXECUTABLE=C:\\Apps\\Discord Phoenix\\Discord.exe",
            "ZED_RESTART_ARGUMENTS=--multi-instance --no-tray",
            "PROTONCORD_IFEO_ROUTED=1",
            "KEEP=yes",
        ]);
        let request = parse_restart_request(&block).unwrap();
        assert_eq!(
            request,
            RestartRequest {
                pid: 4242,
                executable: r"C:\Apps\Discord Phoenix\Discord.exe".into(),
                arguments: Some("--multi-instance --no-tray".into()),
            }
        );

        let cleaned = strip_restart_vars(&block);
        let kept: Vec<String> = iter_env_entries(&cleaned)
            .map(String::from_utf16_lossy)
            .collect();
        assert_eq!(kept, vec!["PATH=C:\\Windows", "KEEP=yes"]);
    }

    #[test]
    fn ignores_non_restart_environment_blocks() {
        let block = make_block(&["PATH=C:\\Windows", "USERPROFILE=C:\\Users\\test"]);
        assert_eq!(parse_restart_request(&block), None);
    }

    #[test]
    fn builds_properly_quoted_fast_restart_command_line() {
        let line = build_command_line(
            Path::new(r"C:\My Tools\protoncordw.exe"),
            999,
            Path::new(r"C:\Local\ProtonnCord\runtime\current"),
            r"C:\Users\me\DiscordPhoenix\app\Discord.exe",
            Some(r#"--flag "a b""#),
        );
        assert_eq!(
            line,
            r#""C:\My Tools\protoncordw.exe" --fast-restart 999 C:\Local\ProtonnCord\runtime\current C:\Users\me\DiscordPhoenix\app\Discord.exe --raw-args "--flag \"a b\"""#
        );
    }
}
