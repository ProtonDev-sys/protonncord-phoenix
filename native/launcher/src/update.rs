//! The launcher's part in updates. An installed ProtonnCord is started
//! through one launcher that stays where it is, `runtime\route`, and a
//! file beside it, `runtime\current`, that names the folder of the runtime
//! in use: a new version is a new folder and a new name in that file, with
//! nothing in the registry to change. The host downloads a newer setup
//! program while Discord runs and leaves it in `updates`; it is run here,
//! before Discord starts, when none of the runtime's files are in use.

use crate::inject;
use protoncord_update::{KEY, Ready, VerifyingKey, key, staged_name, update_lock, version};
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
    let library = |pointer: &Path| {
        let name = fs::read_to_string(pointer).ok()?;
        let name = name.trim();
        runtime_name(name).then(|| named.with_file_name(name).join(HOST))
    };
    let active = library(named);
    if let Some(path) = &active
        && path.is_file()
    {
        return Ok(path.clone());
    }
    if let Some(path) = library(&named.with_file_name("previous")).filter(|path| path.is_file()) {
        return Ok(path);
    }
    Err("No complete ProtonnCord runtime was found. Run the setup program to repair the installation.".into())
}

/// A runtime's folder is named by a digest of its files.
fn runtime_name(name: &str) -> bool {
    name.len() == 16
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Installs the update the host left in `local\updates`, if there is one.
/// Discord starts either way: with the new runtime when this worked, with
/// the one it had when it did not. What names the update stays until setup
/// ends, so a start that was cut short tries again. A setup program that
/// failed is named in `failed.txt`, so that the host does not offer the
/// same one again unasked.
pub(crate) fn apply_staged(local: &Path) {
    if !local.join("updates").join("ready.json").is_file() {
        return;
    }
    let Some(verifying) = key(KEY) else { return };
    apply_verified(local, &verifying, run_installer);
}

/// [`apply_staged`] with the key a release has to be signed with, and what
/// runs its setup program. One that is not newer than what is installed was
/// staged before a newer ProtonnCord was put in by hand: it is removed.
fn apply_verified(local: &Path, verifying: &VerifyingKey, install: impl FnOnce(&Path) -> bool) {
    let updates = local.join("updates");
    let Ok(_guard) = update_lock(&updates) else { return };
    let marker = updates.join("ready.json");
    let Ok(release) = Ready::read(&marker, verifying) else {
        // Not what the host writes for a signed release: nothing is run for
        // it, and the host's next check writes it again.
        let _ = fs::remove_file(marker);
        return;
    };
    let name = staged_name(&release.version);
    let installer = updates.join(&name);
    let runtime = local.join("runtime");
    let current = fs::read_to_string(runtime.join(CURRENT))
        .ok()
        .filter(|id| runtime_name(id.trim()))
        .and_then(|id| fs::read_to_string(runtime.join(id.trim()).join("version")).ok())
        .and_then(|text| version(text.trim()))
        .or_else(|| version(env!("CARGO_PKG_VERSION")));
    if version(&release.version) <= current {
        let _ = fs::remove_file(marker);
        let _ = fs::remove_file(installer);
        return;
    }
    let file = match release.verified_file(&installer) {
        Ok(file) => file,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::InvalidData | std::io::ErrorKind::NotFound
            ) =>
        {
            let _ = fs::remove_file(marker);
            return;
        }
        // It may only be in use now, so it is kept for the next start.
        Err(_) => return,
    };
    // Held open, so what runs is what was checked.
    let installed = install(&installer);
    drop(file);
    let failed = updates.join("failed.txt");
    if installed {
        let _ = fs::remove_file(failed);
    } else if fs::write(failed, name).is_err() {
        return;
    }
    let _ = fs::remove_file(marker);
    if installed {
        let _ = fs::remove_file(installer);
    }
}

fn run_installer(installer: &Path) -> bool {
    let Ok(mut setup) = Command::new(installer)
        .arg("--update")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return false;
    };
    let started = Instant::now();
    loop {
        match setup.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() < LONGEST_UPDATE => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                if setup.kill().is_ok() {
                    let _ = setup.wait();
                }
                return false;
            }
        }
    }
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
            let waits = running
                .iter()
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
            if !waits
                .iter()
                .all(|process| process.exited_within(deadline.saturating_duration_since(Instant::now())))
            {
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
        again
            .spawn()
            .map_err(|error| format!("cannot start Discord again: {error}"))?;
        Ok(0)
    })())
}

/// `--prepare <host> <Discord.exe>`: has the host library look at that
/// Phoenix without starting it, so that its first start need not (see the
/// host's `ahead`). `<host>` is named as the route names it.
pub(crate) fn prepare(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Result<u32, String>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    if args.next()? != "--prepare" {
        return None;
    }
    Some((|| {
        let (Some(named), Some(phoenix)) = (args.next(), args.next()) else {
            return Err("--prepare needs the host and a program".into());
        };
        let host = host(Path::new(&named))?;
        let path: Vec<u16> = host.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the path ends with a zero. The host changes nothing in a
        // launcher it is loaded into.
        let library = unsafe { LoadLibraryW(path.as_ptr()) };
        if library.is_null() {
            return Err(format!("cannot load {}: {}", host.display(), std::io::Error::last_os_error()));
        }
        // SAFETY: the library is loaded and the name ends with a zero.
        let Some(look) = (unsafe { GetProcAddress(library, c"protoncord_prepare_build".as_ptr().cast()) }) else {
            return Err(format!("{} cannot look at a build", host.display()));
        };
        // SAFETY: the export has this signature.
        let look: unsafe extern "C" fn(*const u16, usize) -> u32 = unsafe { std::mem::transmute(look) };
        let phoenix: Vec<u16> = phoenix.encode_wide().collect();
        // SAFETY: the path is as long as is said.
        Ok(unsafe { look(phoenix.as_ptr(), phoenix.len()) })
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
        assert!(host(&current).is_err());
        fs::create_dir_all(library.parent().unwrap()).unwrap();
        fs::write(&library, b"runtime").unwrap();
        assert_eq!(host(&current), Ok(library.clone()));
        fs::write(runtime.join("previous"), "0123456789abcdef").unwrap();
        fs::write(&current, "0000000000000001").unwrap();
        assert_eq!(host(&current), Ok(library.clone()));
        fs::write(&current, "damaged").unwrap();
        assert_eq!(host(&current), Ok(library));
        fs::remove_file(runtime.join("previous")).unwrap();
        for bad in [
            "",
            "..",
            "0123456789ABCDEF",
            "0123456789abcde",
            "0123456789abcdef0",
            "..\\..\\elsewhere\\x",
            "route",
        ] {
            fs::write(&current, bad).unwrap();
            assert!(host(&current).is_err(), "{bad}");
        }
        fs::remove_dir_all(runtime).unwrap();
    }

    fn stage_fixture(local: &Path, version: &str) -> VerifyingKey {
        stage_bytes(local, version, b"installer fixture")
    }

    fn stage_bytes(local: &Path, version: &str, bytes: &[u8]) -> VerifyingKey {
        use ed25519_dalek::{Signer, SigningKey};
        use sha2::{Digest, Sha256};
        let updates = local.join("updates");
        fs::create_dir_all(&updates).unwrap();
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let signing = SigningKey::from_bytes(&[5; 32]);
        let manifest = serde_json::to_vec(&serde_json::json!({
            "version": version, "size": bytes.len(), "sha256": hex(&Sha256::digest(bytes)),
        }))
        .unwrap();
        let signature = hex(&signing.sign(&manifest).to_bytes()).into_bytes();
        let key = signing.verifying_key();
        let (marker, _) = Ready::new(manifest, signature, &key).unwrap();
        fs::write(updates.join(&marker.installer), bytes).unwrap();
        fs::write(updates.join("ready.json"), serde_json::to_vec(&marker).unwrap()).unwrap();
        key
    }

    #[test]
    fn two_launchers_run_a_signed_executable_only_once() {
        let local = folder("two-launchers");
        let exe = fs::read(std::env::current_exe().unwrap()).unwrap();
        let verifying = stage_bytes(&local, "99.0.0", &exe);
        let launches = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    apply_verified(&local, &verifying, |path| {
                        launches.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        // A real Windows process creation with the read lock held.
                        Command::new(path)
                            .arg("--list")
                            .creation_flags(CREATE_NO_WINDOW)
                            .output()
                            .unwrap()
                            .status
                            .success()
                    })
                });
            }
        });
        assert_eq!(launches.into_inner(), 1);
        assert!(!local.join("updates/failed.txt").exists());
        assert!(!local.join("updates/ready.json").exists());
        fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn launch_checks_the_marker_installer_and_installed_version() {
        let local = folder("staged");
        let updates = local.join("updates");
        let ready = updates.join("ready.json");
        let path = updates.join(staged_name("9.9.9"));
        let reject = |_: &Path| -> bool { panic!("unexpected launch") };
        let verifying = stage_fixture(&local, "9.9.9");
        apply_verified(&local, &key(KEY).unwrap(), reject);
        assert!(!ready.exists());
        for field in ["installer", "version", "signature", "manifest"] {
            stage_fixture(&local, "9.9.9");
            let mut marker: serde_json::Value = serde_json::from_slice(&fs::read(&ready).unwrap()).unwrap();
            marker[field] = "changed".into();
            fs::write(&ready, serde_json::to_vec(&marker).unwrap()).unwrap();
            apply_verified(&local, &verifying, reject);
            assert!(!ready.exists());
        }
        stage_fixture(&local, "9.9.9");
        fs::write(&path, b"installer fixturE").unwrap();
        apply_verified(&local, &verifying, reject);
        assert!(!ready.exists());
        let runtime = local.join("runtime");
        let current = runtime.join("0123456789abcdef");
        fs::create_dir_all(&current).unwrap();
        fs::write(runtime.join(CURRENT), "0123456789abcdef").unwrap();
        // One that is not newer is removed, however the numbers are written.
        for installed in ["9.9.9", "9.9.10", "9.10.0", "10.0.0"] {
            fs::write(current.join("version"), installed).unwrap();
            stage_fixture(&local, "9.9.9");
            apply_verified(&local, &verifying, reject);
            assert!(!ready.exists() && !path.exists(), "over {installed}");
        }
        fs::write(current.join("version"), "9.9.8").unwrap();
        stage_fixture(&local, "9.9.9");
        let mut ran = false;
        apply_verified(&local, &verifying, |_| {
            ran = true;
            true
        });
        assert!(ran && !ready.exists() && !path.exists());
        fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn a_verified_update_is_locked_and_only_consumed_after_setup_finishes() {
        let local = folder("failed");
        let updates = local.join("updates");
        let ready = updates.join("ready.json");
        let verifying = stage_fixture(&local, "9.9.9");
        apply_verified(&local, &verifying, |path| {
            assert!(ready.exists());
            assert!(fs::write(path, b"replacement").is_err());
            false
        });
        assert_eq!(
            fs::read_to_string(updates.join("failed.txt")).unwrap(),
            staged_name("9.9.9")
        );
        assert!(!ready.exists());
        assert!(updates.join(staged_name("9.9.9")).exists());
        stage_fixture(&local, "9.9.9");
        let mut calls = 0;
        for _ in 0..2 {
            apply_verified(&local, &verifying, |_| {
                calls += 1;
                true
            });
        }
        assert_eq!(calls, 1);
        assert!(!ready.exists() && !updates.join("failed.txt").exists());
        assert!(!updates.join(staged_name("9.9.9")).exists());
        fs::remove_dir_all(local).unwrap();
    }
}
