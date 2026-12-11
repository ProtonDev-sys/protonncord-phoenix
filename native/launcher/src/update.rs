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
        let launcher = protoncord_hook::location::launcher_for(&program);
        let running = if pid == 0 {
            inject::find_running(&program).map_err(|error| error.to_string())?
        } else if inject::matches_image(pid, &program).map_err(|error| error.to_string())? {
            vec![pid]
        } else if launcher.is_some() {
            return Err("Discord has already closed or changed. Start it from its launcher.".into());
        } else {
            Vec::new()
        };
        if launcher.is_some() && !running.is_empty() {
            // Phoenix owns the account stores. Ask it to flush them and wait
            // for the exact processes we found before opening the launcher.
            let waits = running.iter()
                .filter_map(|&id| inject::ParentWait::open_matching(id, &program))
                .collect::<Vec<_>>();
            if waits.is_empty() {
                return Err("Could not verify the running Discord. Quit it and start it again.".into());
            }
            let mut quit = Command::new(&program)
                .arg("--phoenix-setup-quit")
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|error| format!("could not ask Discord to quit: {error}"))?;
            let deadline = Instant::now() + Duration::from_secs(30);
            if !waits.iter().all(|process| process.exited_within(deadline.saturating_duration_since(Instant::now()))) {
                return Err("Discord did not finish closing. Quit it from the tray and start it again.".into());
            }
            let _ = quit.try_wait();
        } else {
            // Standalone builds have no integrated setup helper.
            for id in running {
                inject::stop(id).map_err(|error| format!("cannot close Discord: {error}"))?;
            }
        }
        let start = launcher.unwrap_or(program);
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
