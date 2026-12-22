//! Keeps an installed ProtonnCord up to date.
//!
//! A while after Discord starts, and every few hours after, the host asks
//! the repository's latest release which version it is. A newer one is
//! downloaded and left in `updates` for the launcher, which installs it
//! the next time Discord starts: nothing is replaced under a running
//! Discord. The user is told once that it is ready, and settings offers to
//! restart Discord there and then.
//!
//! Only what the release key signed is ever kept. A release says which
//! version it is and what its setup program is, by length and SHA-256, in
//! `update.json`; `update.json.sig` is the key's signature of that file.
//! The host is built with the key's public half, so whoever serves the
//! files, and however they got there, can offer nothing but a release the
//! publisher made, and nothing older than what is installed.

use ed25519_dalek::VerifyingKey;
use protoncord_update::{KEY, Ready, key, signature_version, staged_name, update_lock, version};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};

const SITE: &str = "github.com";
const RELEASES: &str = "/ProtonDev-sys/protonncord-phoenix/releases";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const SETUP: &str = "ProtonnCord-Setup.exe";
const FIRST_CHECK: Duration = Duration::from_secs(45);
const BETWEEN_CHECKS: Duration = Duration::from_secs(6 * 60 * 60);

/// Where releases are fetched from.
enum Source {
    /// The repository's releases.
    Site,
    /// A folder holding one: a test's.
    Folder(PathBuf),
}

impl Source {
    /// A file of the latest release, or of the release `of`.
    fn get(&self, name: &str, of: Option<&str>, largest: u64) -> Result<Vec<u8>, String> {
        match self {
            Self::Folder(folder) => {
                let bytes = fs::read(folder.join(name)).map_err(|error| format!("cannot read {name}: {error}"))?;
                if bytes.len() as u64 > largest {
                    Err(format!("{name} is too large"))
                } else {
                    Ok(bytes)
                }
            }
            Self::Site => {
                let path = match of {
                    Some(version) => format!("{RELEASES}/download/v{version}/{name}"),
                    None => format!("{RELEASES}/latest/download/{name}"),
                };
                match crate::net::public_get(SITE, &path, largest as usize)? {
                    (200, bytes) => Ok(bytes),
                    (status, _) => Err(format!("{name} was not served (HTTP {status})")),
                }
            }
        }
    }
}

fn replace(destination: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let partial = destination.with_extension(format!("{}.partial", std::process::id()));
    let mut file = fs::File::create_new(&partial)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&partial, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Current,
    Ready(String),
    InstallFailed,
}

fn waiting(updates: &Path, key: &VerifyingKey, installed: &str) -> Option<String> {
    let release = Ready::read(&updates.join("ready.json"), key).ok()?;
    if version(&release.version)? <= version(installed)? {
        return None;
    }
    release
        .verified_file(&updates.join(staged_name(&release.version)))
        .ok()?;
    Some(release.version)
}

fn stage(source: &Source, key: &VerifyingKey, installed: &str, updates: &Path, manual: bool) -> Result<Stage, String> {
    let manifest = source.get("update.json", None, 4096)?;
    let tag = signature_version(&manifest);
    let signature = source.get("update.json.sig", tag.as_deref(), 4096)?;
    let (marker, release) = Ready::new(manifest, signature, key)?;
    let current = version(installed).ok_or("invalid installed version")?;
    if version(&release.version).ok_or("invalid release version")? <= current {
        return Ok(waiting(updates, key, installed).map_or(Stage::Current, Stage::Ready));
    }
    // A stale mirror should never make us download an older package
    // when we already have a newer, valid one. Repeat under the lock
    // before committing in case another process stages one in the meantime.
    let ready = updates.join("ready.json");
    if let Ok(old) = Ready::read(&ready, key)
        && version(&old.version) > version(&release.version)
        && old.verified_file(&updates.join(staged_name(&old.version))).is_ok()
    {
        return Ok(Stage::Ready(old.version));
    }
    let failed = updates.join("failed.txt");
    let previous_failure = || fs::read_to_string(&failed).is_ok_and(|text| text.trim() == marker.installer);
    if !manual && previous_failure() {
        return Ok(Stage::InstallFailed);
    }
    let setup = updates.join(&marker.installer);
    let download = if release.verified_file(&setup).is_ok() {
        None
    } else {
        let bytes = source.get(SETUP, Some(&release.version), release.size)?;
        if !release.matches(&bytes) {
            return Err("the setup program is not the one the release describes".into());
        }
        Some(bytes)
    };
    fs::create_dir_all(updates).map_err(|error| error.to_string())?;
    let _guard = update_lock(updates).map_err(|error| error.to_string())?;
    if !manual && previous_failure() {
        return Ok(Stage::InstallFailed);
    }
    let previous = Ready::read(&ready, key).ok();
    if let Some(old) = &previous
        && version(&old.version) > version(&release.version)
        && old.verified_file(&updates.join(staged_name(&old.version))).is_ok()
    {
        return Ok(Stage::Ready(old.version.clone()));
    }
    if let Some(bytes) = download {
        replace(&setup, &bytes).map_err(|error| format!("cannot keep the update: {error}"))?;
    } else if !setup.is_file() {
        return Err("staged installer disappeared during the check".into());
    }
    // Publish only after the complete file is on disk. The launcher checks
    // the signature and file independently before starting any program.
    if previous.as_ref() != Some(&release) {
        let bytes = serde_json::to_vec(&marker).map_err(|error| error.to_string())?;
        replace(&ready, &bytes).map_err(|error| format!("cannot keep the update: {error}"))?;
    }
    if let Some(old) = previous
        && old.version != release.version
    {
        let _ = fs::remove_file(updates.join(staged_name(&old.version)));
    }
    if previous_failure() {
        let _ = fs::remove_file(failed);
    }
    Ok(Stage::Ready(release.version))
}

static READY: Mutex<Option<String>> = Mutex::new(None);

/// The version that will be installed when Discord next starts, if one is
/// waiting.
pub(crate) fn ready() -> Option<String> {
    READY.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// A started copy that keeps everything in a folder of its own is a test
/// or a portable run: it is not the installed copy and updates nothing,
/// unless it is a test of updating, which names the folder its release is
/// in and the key that signed it.
fn source() -> Option<(Source, VerifyingKey)> {
    if std::env::var_os("PROTONCORD_HOME").is_none() {
        return Some((Source::Site, key(KEY)?));
    }
    let folder = std::env::var_os("PROTONCORD_UPDATE_FROM")?;
    let test_key = std::env::var("PROTONCORD_UPDATE_KEY").ok()?;
    Some((Source::Folder(folder.into()), key(&test_key)?))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Portable,
    Idle,
    Checking,
    Current,
    InstallFailed,
    Failed,
}

static STATUS: Mutex<Status> = Mutex::new(Status::Portable);
static WAKE: std::sync::Condvar = std::sync::Condvar::new();

pub(crate) fn status() -> Status {
    *STATUS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has the setup program of an update do what it can while Discord is still
/// open, so that the start that installs it is not a slow one. That start
/// does whatever was not done here.
fn prepare(setup: &Path) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
    let status = std::process::Command::new(setup).arg("--prepare").creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS).status();
    match status {
        Ok(status) if status.success() => crate::log("update", "INFO", "the update was prepared for Discord's next start"),
        Ok(status) => crate::log("update", "WARN", &format!("the update prepares when Discord starts: setup ended with {status}")),
        Err(error) => crate::log("update", "WARN", &format!("the update prepares when Discord starts: {error}")),
    }
}

/// Wake the same worker that checks at startup. A second click during
/// verification cannot start another download or overwrite a staged file.
pub(crate) fn check_now() {
    let mut status = STATUS.lock().unwrap_or_else(PoisonError::into_inner);
    if !matches!(*status, Status::Portable | Status::Checking) {
        *status = Status::Checking;
        WAKE.notify_one();
    }
}

pub(crate) fn start(local: &Path) {
    let Some((source, key)) = source() else { return };
    let updates = local.join("updates");
    let mut delay = if matches!(source, Source::Folder(_)) {
        Duration::from_secs(1)
    } else {
        FIRST_CHECK
    };
    *STATUS.lock().unwrap_or_else(PoisonError::into_inner) = Status::Idle;
    let worker = std::thread::Builder::new()
        .name("protoncord-update".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut retry = Duration::from_secs(60);
            loop {
                let guard = STATUS.lock().unwrap_or_else(PoisonError::into_inner);
                let (mut status, _) = WAKE
                    .wait_timeout_while(guard, delay, |s| *s != Status::Checking)
                    .unwrap_or_else(PoisonError::into_inner);
                let manual = *status == Status::Checking;
                *status = Status::Checking;
                drop(status);
                let result = stage(&source, &key, VERSION, &updates, manual);
                delay = if result.is_err() {
                    let next = retry;
                    retry = (retry * 2).min(Duration::from_secs(60 * 60));
                    next
                } else {
                    retry = Duration::from_secs(60);
                    BETWEEN_CHECKS
                };
                let next = match result {
                    Ok(Stage::Ready(release)) => {
                        let new = READY
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .replace(release.clone())
                            .as_ref()
                            != Some(&release);
                        if new {
                            crate::log(
                                "update",
                                "INFO",
                                &format!("ProtonnCord {release} is ready and installs when Discord next starts"),
                            );
                            let _ = crate::window::balloon(
                                0x5550_4454,
                                "ProtonnCord",
                                &format!("ProtonnCord {release} is ready"),
                                "Quit and reopen Discord to install the update.",
                            );
                            if matches!(source, Source::Site) {
                                prepare(&updates.join(staged_name(&release)));
                            }
                        }
                        Status::Current
                    }
                    Ok(stage) => {
                        *READY.lock().unwrap_or_else(PoisonError::into_inner) = None;
                        if stage == Stage::InstallFailed {
                            Status::InstallFailed
                        } else {
                            Status::Current
                        }
                    }
                    Err(error) => {
                        crate::log("update", "WARN", &format!("no update check: {error}"));
                        *READY.lock().unwrap_or_else(PoisonError::into_inner) = waiting(&updates, &key, VERSION);
                        Status::Failed
                    }
                };
                *STATUS.lock().unwrap_or_else(PoisonError::into_inner) = next;
                if crate::settings::is_available() && crate::startup::prepared() {
                    crate::window::refresh();
                }
            }
        });
    if let Err(error) = worker {
        *STATUS.lock().unwrap_or_else(PoisonError::into_inner) = Status::Portable;
        crate::log("update", "WARN", &format!("could not start update worker: {error}"));
    }
}

/// Closes this Discord and starts it again, which installs the update on
/// the way.
pub(crate) fn restart() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let discord = std::env::current_exe().map_err(|error| error.to_string())?;
    // Started again plainly, a copy with a folder of its own would come
    // back as the installed one.
    if std::env::var_os("PROTONCORD_HOME").is_some() {
        crate::log(
            "update",
            "INFO",
            "restart asked for; this copy keeps its own folder and is left running",
        );
        return Ok(());
    }
    let local = crate::local_directory().map_err(|error| error.to_string())?;
    let installed = local.join("runtime").join("route").join("protoncordw.exe");
    let beside = crate::module_path().map(|host| host.with_file_name("protoncordw.exe"));
    let launcher = if installed.is_file() {
        installed
    } else {
        beside.ok_or("the launcher was not found")?
    };
    // Both Settings and Ctrl+R can request a restart while Phoenix is
    // flushing. Never start a second helper for the same shutdown.
    static RESTART: Mutex<Option<std::process::Child>> = Mutex::new(None);
    let mut child = RESTART.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(previous) = child.as_mut()
        && previous.try_wait().map_err(|error| error.to_string())?.is_none()
    {
        return Ok(());
    }
    *child = Some(
        std::process::Command::new(&launcher)
            .arg("--restart")
            .arg(std::process::id().to_string())
            .arg(&discord)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", launcher.display()))?,
    );
    crate::log("restart", "INFO", "requested a restart through the installed launcher");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use protoncord_update::LARGEST_SETUP;
    use sha2::{Digest, Sha256};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A release in a folder, signed by a key of the test's own.
    fn release(folder: &Path, signer: &SigningKey, release: &str, setup: &[u8]) {
        fs::create_dir_all(folder).unwrap();
        let manifest = format!(
            r#"{{"version":"{release}","size":{},"sha256":"{}"}}"#,
            setup.len(),
            hex(&Sha256::digest(setup))
        );
        fs::write(folder.join("update.json"), &manifest).unwrap();
        fs::write(
            folder.join("update.json.sig"),
            hex(&signer.sign(manifest.as_bytes()).to_bytes()),
        )
        .unwrap();
        fs::write(folder.join(SETUP), setup).unwrap();
    }

    /// A fresh test process has no prepared Phoenix image or window. Use a
    /// disposable home and a locally signed fixture, never the live updater.
    #[test]
    fn paused_host_can_still_stage_a_compatibility_fix() {
        const CHILD: &str = "PROTONCORD_RECOVERY_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert!(std::env::var_os("PROTONCORD_HOME").is_some());
            assert!(matches!(source(), Some((Source::Folder(_), _))));
            assert!(!crate::startup::prepared());
            crate::run().unwrap();
            check_now();
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while status() == Status::Checking && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(ready().as_deref(), Some("99.0.0"));
            return;
        }
        let root = std::env::temp_dir().join(format!("pc-paused-update-{}", std::process::id()));
        let from = root.join("release");
        let home = root.join("home");
        let signer = SigningKey::from_bytes(&[33; 32]);
        release(&from, &signer, "99.0.0", b"offline compatibility fixture");
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "update::tests::paused_host_can_still_stage_a_compatibility_fix"])
            .env(CHILD, "1")
            .env("PROTONCORD_HOME", &home)
            .env("PROTONCORD_UPDATE_FROM", &from)
            .env("PROTONCORD_UPDATE_KEY", hex(&signer.verifying_key().to_bytes()))
            .output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
        assert!(home.join("updates/ready.json").is_file());
        assert!(fs::read_to_string(home.join("logs/compatibility.txt")).unwrap().contains("paused"));
        assert!(!home.join("plugins").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_key_the_host_is_built_with_is_a_key() {
        assert!(
            key(KEY).is_some(),
            "release.pub does not hold a public key: run cargo xtask release-key"
        );
        assert!(version(VERSION).is_some());
    }

    #[test]
    fn versions_are_three_numbers_and_compare_as_numbers() {
        assert_eq!(version("0.3.0"), Some([0, 3, 0]));
        assert!(version("0.10.0") > version("0.9.9") && version("1.0.0") > version("0.99.99"));
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1.2.-3",
            "1..3",
            "v1.2.3",
            "1.2.3 ",
            "1.2.3/..",
            "1.2.9999999",
        ] {
            assert_eq!(version(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_a_newer_release_the_key_signed_is_kept() {
        let root = std::env::temp_dir().join(format!("protoncord-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (from, updates) = (root.join("release"), root.join("updates"));
        let signer = SigningKey::from_bytes(&[7; 32]);
        let key = signer.verifying_key();
        let source = Source::Folder(from.clone());
        let staged = |installed: &str| stage(&source, &key, installed, &updates, false);

        release(&from, &signer, "1.2.3", b"the setup program");
        // Not newer than what is installed: nothing is fetched.
        assert_eq!(staged("1.2.3"), Ok(Stage::Current));
        assert_eq!(staged("2.0.0"), Ok(Stage::Current));
        assert!(!updates.exists());
        // Newer: it waits for the launcher under the name the launcher takes.
        assert_eq!(staged("1.2.2"), Ok(Stage::Ready("1.2.3".into())));
        assert_eq!(
            fs::read(updates.join("ProtonnCord-Setup-1.2.3.exe")).unwrap(),
            b"the setup program"
        );
        let ready: serde_json::Value = serde_json::from_slice(&fs::read(updates.join("ready.json")).unwrap()).unwrap();
        assert_eq!(ready["installer"], "ProtonnCord-Setup-1.2.3.exe");
        // Asked again, what is there is not fetched again.
        fs::remove_file(from.join(SETUP)).unwrap();
        assert_eq!(staged("1.2.2"), Ok(Stage::Ready("1.2.3".into())));
        // One the launcher could not install is not offered again.
        fs::write(updates.join("failed.txt"), "ProtonnCord-Setup-1.2.3.exe").unwrap();
        assert_eq!(staged("1.2.2"), Ok(Stage::InstallFailed));
        assert_eq!(
            stage(&source, &key, "1.2.2", &updates, true),
            Ok(Stage::Ready("1.2.3".into()))
        );
        assert!(!updates.join("failed.txt").exists());
        assert_eq!(waiting(&updates, &key, "1.2.2").as_deref(), Some("1.2.3"));
        release(&from, &signer, "1.2.4", b"new setup");
        assert_eq!(staged("1.2.2"), Ok(Stage::Ready("1.2.4".into())));
        assert!(!updates.join(staged_name("1.2.3")).exists());
        release(&from, &signer, "1.2.3", b"previous setup");
        fs::remove_file(from.join(SETUP)).unwrap();
        assert_eq!(staged("1.2.2"), Ok(Stage::Ready("1.2.4".into())));
        fs::remove_dir_all(&updates).unwrap();

        // A setup program that is not the one described.
        release(&from, &signer, "1.2.3", b"the setup program");
        fs::write(from.join(SETUP), b"another setup program").unwrap();
        assert!(staged("1.2.2").unwrap_err().contains("too large"));
        fs::write(from.join(SETUP), b"the setup progrAm").unwrap();
        assert!(staged("1.2.2").unwrap_err().contains("not the one"));
        // A description changed after it was signed, or signed by another.
        release(&from, &signer, "1.2.3", b"the setup program");
        let changed = fs::read_to_string(from.join("update.json"))
            .unwrap()
            .replace("1.2.3", "1.2.4");
        fs::write(from.join("update.json"), changed).unwrap();
        assert!(staged("1.2.2").unwrap_err().contains("not signed"));
        release(&from, &SigningKey::from_bytes(&[8; 32]), "1.2.3", b"the setup program");
        assert!(staged("1.2.2").unwrap_err().contains("not signed"));
        fs::write(from.join("update.json.sig"), "zz").unwrap();
        assert!(staged("1.2.2").unwrap_err().contains("signature"));
        // Signed, but not a release: a version that is no version would
        // name a file anywhere.
        for manifest in [
            r#"{"version":"..\\..\\x","size":1,"sha256":"00"}"#.to_owned(),
            format!(r#"{{"version":"9.9.9","size":0,"sha256":"{}"}}"#, "0".repeat(64)),
            format!(
                r#"{{"version":"9.9.9","size":{},"sha256":"{}"}}"#,
                LARGEST_SETUP + 1,
                "0".repeat(64)
            ),
            format!(
                r#"{{"version":"9.9.9","size":1,"sha256":"{}","run":"cmd"}}"#,
                "0".repeat(64)
            ),
        ] {
            fs::write(from.join("update.json"), &manifest).unwrap();
            fs::write(
                from.join("update.json.sig"),
                hex(&signer.sign(manifest.as_bytes()).to_bytes()),
            )
            .unwrap();
            assert!(staged("1.2.2").unwrap_err().contains("not described"), "{manifest}");
        }
        assert!(!updates.exists(), "something that was refused was kept");
        fs::remove_dir_all(&root).unwrap();
    }

    /// The release the site serves, checked with the key the host is built
    /// with. For after one is published:
    /// `cargo test -p protoncord-phoenix-host --lib published -- --ignored`.
    #[test]
    #[ignore = "needs the network and a published release"]
    fn the_published_release_is_fetched_whole_from_the_site() {
        let updates = std::env::temp_dir().join(format!("protoncord-published-{}", std::process::id()));
        let _ = fs::remove_dir_all(&updates);
        let staged = stage(&Source::Site, &key(KEY).unwrap(), "0.0.0", &updates, false).unwrap();
        let Stage::Ready(staged) = staged else {
            panic!("expected a newer release")
        };
        assert!(version(&staged).is_some());
        assert!(updates.join(staged_name(&staged)).is_file() && updates.join("ready.json").is_file());
        fs::remove_dir_all(updates).unwrap();
    }
}
