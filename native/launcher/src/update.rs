//! The launcher's part in updates. An installed ProtonnCord is started
//! through one launcher that stays where it is, `runtime\route`, and a
//! file beside it, `runtime\current`, that names the folder of the runtime
//! in use: a new version is a new folder and a new name in that file, with
//! nothing in the registry to change. The host downloads a newer setup
//! program while Discord runs and leaves it in `updates`; it is run here,
//! before Discord starts, when none of the runtime's files are in use.

use crate::inject;
use std::{
    ffi::OsStr,
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

/// The file that names the runtime in use.
const CURRENT: &str = "current";
const HOST: &str = "protoncord_phoenix_host.dll";
/// How long a setup program gets to install an update before Discord
/// starts without it.
const LONGEST_UPDATE: Duration = Duration::from_secs(120);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The host library the route names: the library itself, or the file that
/// says which runtime is current, for that runtime's.
pub(crate) fn host(named: &Path) -> Result<PathBuf, String> {
    if named.file_name() != Some(OsStr::new(CURRENT)) {
        return Ok(named.to_owned());
    }
    let name = fs::read_to_string(named).map_err(|error| format!("cannot read which runtime is installed: {error}"))?;
    let name = name.trim();
    if !runtime_name(name) {
        return Err("the file naming the installed runtime does not name one".into());
    }
    Ok(named.with_file_name(name).join(HOST))
}

/// A runtime's folder is named by a digest of its files.
fn runtime_name(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A setup program's name as the host stages it: one file, in `updates`.
fn staged_name(name: &str) -> bool {
    name.len() <= 100
        && name.starts_with("ProtonnCord-Setup")
        && name.ends_with(".exe")
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

/// The setup program waiting in `updates`, if one is. It is tried once:
/// what names it is removed before it runs.
fn staged(updates: &Path) -> Option<PathBuf> {
    let ready = updates.join("ready.json");
    let text = fs::read_to_string(&ready).ok()?;
    let _ = fs::remove_file(&ready);
    let named: serde_json::Value = serde_json::from_str(&text).ok()?;
    let name = named.get("installer")?.as_str()?;
    staged_name(name).then(|| updates.join(name)).filter(|installer| installer.is_file())
}

/// Installs the update the host left in `local\updates`, if there is one.
/// Discord starts either way: with the new runtime when this worked, with
/// the one it had when it did not. A setup program that failed is named in
/// `failed.txt`, so that the host does not fetch the same one again.
pub(crate) fn apply_staged(local: &Path) {
    let updates = local.join("updates");
    let Some(installer) = staged(&updates) else {
        return;
    };
    let installed = Command::new(&installer)
        .arg("--update")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()
        .is_some_and(|mut setup| {
            let started = Instant::now();
            loop {
                match setup.try_wait() {
                    Ok(Some(status)) => return status.success(),
                    Ok(None) if started.elapsed() < LONGEST_UPDATE => std::thread::sleep(Duration::from_millis(50)),
                    _ => {
                        let _ = setup.kill();
                        return false;
                    }
                }
            }
        });
    let failed = updates.join("failed.txt");
    if installed {
        let _ = fs::remove_file(failed);
    } else if let Some(name) = installer.file_name() {
        let _ = fs::write(failed, name.to_string_lossy().as_bytes());
    }
    let _ = fs::remove_file(installer);
}

/// `--restart <pid> <Discord.exe>`: ends that Discord, or with 0 every one
/// running from that file, and starts it again. Started plainly, it comes
/// back through the route like any other start, so an update that was
/// waiting is installed on the way.
pub(crate) fn restart(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Result<u32, String>> {
    if args.next()? != "--restart" {
        return None;
    }
    Some((|| {
        let pid: u32 = args
            .next()
            .and_then(|pid| pid.to_str()?.parse().ok())
            .ok_or("--restart needs a process and a program")?;
        let program = PathBuf::from(args.next().ok_or("--restart needs a process and a program")?);
        // Only ever a process that is running that program: a number alone
        // may by now be something else's.
        if pid != 0 {
            if inject::matches_image(pid, &program).map_err(|error| error.to_string())? {
                inject::stop(pid).map_err(|error| format!("cannot close Discord: {error}"))?;
            }
        } else {
            let running = inject::find_running(&program).map_err(|error| error.to_string())?;
            for &running in &running {
                inject::stop(running).map_err(|error| format!("cannot close Discord: {error}"))?;
            }
        }
        // Discord's own install starts again from its launcher, which knows
        // which build is current and carries the route that holds across
        // Discord's updates.
        let start = protoncord_hook::location::launcher_for(&program).unwrap_or(program);
        let mut again = Command::new(&start);
        // What earlier routes left in Phoenix's environment.
        again.env_remove("PROTONCORD_IFEO_ROUTED");
        if let Some(folder) = start.parent() {
            again.current_dir(folder);
        }
        again.spawn().map_err(|error| format!("cannot start Discord again: {error}"))?;
        Ok(0)
    })())
}

/// `--fast-restart <pid> <host-or-current> <Discord.exe> [--raw-args <str> | -- <args...>]`:
/// native replacement for GPUI's slow PowerShell Ctrl+R restart script.
///
/// Opens a kernel wait handle to `pid` (zero polling), overlaps creating the
/// replacement Phoenix process (suspended + host DLL queued + IFEO bypassed)
/// with the old process's shutdown whenever no staged update is pending, then
/// resumes the new process the instant the old one exits.
pub(crate) fn fast_restart(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Result<u32, String>> {
    if args.next()? != "--fast-restart" {
        return None;
    }
    Some((|| {
        let pid: u32 = args
            .next()
            .and_then(|pid| pid.to_str()?.parse().ok())
            .ok_or("--fast-restart needs a parent PID, host path, and executable")?;
        let host_spec = PathBuf::from(
            args.next()
                .ok_or("--fast-restart needs a host path and executable")?,
        );
        let program = PathBuf::from(
            args.next()
                .ok_or("--fast-restart needs an executable path")?,
        );
        let mut raw_args: Option<String> = None;
        let mut argv: Vec<String> = Vec::new();
        while let Some(arg) = args.next() {
            if arg == "--raw-args" {
                let value = args
                    .next()
                    .ok_or("--raw-args needs a value")?
                    .into_string()
                    .map_err(|_| "restart arguments are invalid Unicode".to_owned())?;
                raw_args = Some(value);
            } else if arg == "--" {
                for rest in args {
                    argv.push(
                        rest.into_string()
                            .map_err(|_| "restart argument is invalid Unicode".to_owned())?,
                    );
                }
                break;
            } else {
                argv.push(
                    arg.into_string()
                        .map_err(|_| "restart argument is invalid Unicode".to_owned())?,
                );
            }
        }
        if !program.is_file() {
            return Err(format!("Phoenix was not found at {}", program.display()));
        }
        let program = program.canonicalize().map_err(|error| error.to_string())?;
        // Open the parent wait handle first while `pid` is guaranteed live,
        // verifying its image path so PID reuse can never stall on another app.
        let parent = (pid != 0)
            .then(|| inject::ParentWait::open_matching(pid, &program))
            .flatten();

        // Strip restart/route markers so the child starts with a clean env.
        // SAFETY: this launcher process is single-threaded before CreateProcessW.
        unsafe {
            std::env::remove_var("ZED_RESTART_PID");
            std::env::remove_var("ZED_RESTART_EXECUTABLE");
            std::env::remove_var("ZED_RESTART_ARGUMENTS");
            std::env::remove_var("PROTONCORD_IFEO_ROUTED");
        }

        let installed = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|local| local.join("ProtonnCord"));
        let has_staged_update = host_spec.file_name() == Some(OsStr::new(CURRENT))
            && installed
                .as_ref()
                .is_some_and(|dir| dir.join("updates").join("ready.json").is_file());

        let prepare = |resolved_host: &Path| -> Result<inject::SuspendedProcess, String> {
            let resolved_host = resolved_host
                .canonicalize()
                .map_err(|error| error.to_string())?;
            if !resolved_host.is_file() {
                return Err(format!("missing runtime library {}", resolved_host.display()));
            }
            match raw_args.as_deref() {
                Some(raw) => inject::prepare_suspended_raw(&program, raw, &resolved_host, true),
                None => inject::prepare_suspended(&program, &argv, &resolved_host, true),
            }
            .map_err(|error| error.to_string())
        };

        if has_staged_update {
            // Wait for old Phoenix to release the old runtime DLL before applying the update.
            if let Some(parent) = parent {
                parent.wait();
            }
            if let Some(installed) = installed.as_deref() {
                apply_staged(installed);
            }
            let resolved_host = host(&host_spec)?;
            let suspended = prepare(&resolved_host)?;
            suspended.resume().map_err(|error| error.to_string())?;
        } else {
            // Overlap creating the suspended replacement process + mapping the
            // 500 MB image + queuing host.dll with the old Phoenix's shutdown.
            let resolved_host = host(&host_spec)?;
            let suspended = prepare(&resolved_host)?;
            if let Some(parent) = parent {
                parent.wait();
            }
            suspended.resume().map_err(|error| error.to_string())?;
        }
        Ok(0)
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("protoncord-launcher-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_route_names_a_library_or_the_file_that_names_the_runtime() {
        let runtime = folder("current");
        let library = runtime.join("0123456789abcdef").join(HOST);
        assert_eq!(host(&library), Ok(library.clone()));
        let current = runtime.join(CURRENT);
        assert!(host(&current).is_err());
        fs::write(&current, "0123456789abcdef\r\n").unwrap();
        assert_eq!(host(&current), Ok(library));
        for bad in ["", "..", "0123456789ABCDEF", "0123456789abcde", "0123456789abcdef0", "..\\..\\elsewhere\\x", "route"] {
            fs::write(&current, bad).unwrap();
            assert!(host(&current).is_err(), "{bad}");
        }
        fs::remove_dir_all(runtime).unwrap();
    }

    #[test]
    fn a_staged_update_is_one_plainly_named_setup_program_tried_once() {
        let updates = folder("staged");
        assert_eq!(staged(&updates), None);
        let name = "ProtonnCord-Setup-1.2.3.exe";
        fs::write(updates.join(name), b"MZ").unwrap();
        let ready = updates.join("ready.json");
        for bad in [
            r#"{"installer":"..\\ProtonnCord-Setup-1.2.3.exe"}"#,
            r#"{"installer":"C:\\Windows\\System32\\cmd.exe"}"#,
            r#"{"installer":"cmd.exe"}"#,
            r#"{"installer":"ProtonnCord-Setup-9.exe"}"#,
            r#"{"installer":7}"#,
            "not json",
        ] {
            fs::write(&ready, bad).unwrap();
            assert_eq!(staged(&updates), None, "{bad}");
            assert!(!ready.exists(), "{bad}");
        }
        fs::write(&ready, format!(r#"{{"installer":"{name}"}}"#)).unwrap();
        assert_eq!(staged(&updates), Some(updates.join(name)));
        assert_eq!(staged(&updates), None);
        fs::remove_dir_all(updates).unwrap();
    }

    #[test]
    fn a_staged_update_that_does_not_install_is_remembered_and_removed() {
        let local = folder("failed");
        let updates = local.join("updates");
        fs::create_dir_all(&updates).unwrap();
        let name = "ProtonnCord-Setup-1.2.3.exe";
        // Not a program at all: it cannot even start.
        fs::write(updates.join(name), b"not a program").unwrap();
        fs::write(updates.join("ready.json"), format!(r#"{{"installer":"{name}"}}"#)).unwrap();
        apply_staged(&local);
        assert_eq!(fs::read_to_string(updates.join("failed.txt")).unwrap(), name);
        assert!(!updates.join(name).exists() && !updates.join("ready.json").exists());
        fs::remove_dir_all(local).unwrap();
    }
}
