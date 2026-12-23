//! A separate Phoenix for tests, started through the built launcher.

use crate::files::{self, Result};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Foundation::CloseHandle,
    System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess},
};

/// A test Phoenix that is stopped when dropped, even if a check fails.
pub struct Phoenix {
    pub pid: u32,
    pub home: PathBuf,
}

impl Phoenix {
    /// Starts Phoenix with ProtonnCord, keeping everything in `home`, signed
    /// in to the tests' own Discord.
    pub fn launch(home: &Path, environment: &[(&str, &str)]) -> Result<Self> {
        let data = test_data()?;
        wait_to_sign_in()?;
        Self::start(home, environment, &data, true)
    }

    /// The same, signed in to no account: for a check that needs none.
    pub fn launch_signed_out(home: &Path, environment: &[(&str, &str)]) -> Result<Self> {
        Self::start(home, environment, &signed_out_data()?, true)
    }

    /// `tested`: by a check, whose posted mouse input counts as the mouse's own.
    fn start(home: &Path, environment: &[(&str, &str)], data: &Path, tested: bool) -> Result<Self> {
        let launcher = files::release().join("protoncord.exe");
        // A check may give Phoenix a data folder of its own.
        let used = environment
            .iter()
            .find(|(name, _)| *name == DATA_DIR)
            .map_or_else(|| data.to_owned(), |(_, folder)| PathBuf::from(folder));
        fresh_start(&used);
        let mut command = Command::new(&launcher);
        if tested {
            command.env("PROTONCORD_TEST_INPUT", "1");
        }
        let output = command
            .args(["--home", &home.to_string_lossy(), "--"])
            .args(ARGUMENTS)
            .env(DATA_DIR, data)
            .env(OLD_CLIENT_DIR, no_old_client()?)
            .envs(environment.iter().copied())
            .output()
            .map_err(|error| format!("cannot run {}: {error}", launcher.display()))?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        let pid = text
            .split("Phoenix PID ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|pid| pid.parse().ok())
            .ok_or_else(|| format!("the launcher did not start Phoenix:\n{text}"))?;
        Ok(Self {
            pid,
            home: home.to_owned(),
        })
    }

    pub fn log(&self) -> String {
        fs::read_to_string(self.home.join("logs").join("latest.log")).unwrap_or_default()
    }

    /// Waits until the log contains `text` `count` times.
    pub fn wait_for_log(&self, text: &str, count: usize, timeout: Duration) -> Result {
        let deadline = Instant::now() + timeout;
        loop {
            let log = self.log();
            if log.matches(text).count() >= count {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "the log never showed {text:?} ({count} times):\n{log}"
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Phoenix's own variable for where it keeps its data.
pub const DATA_DIR: &str = "LIBDISCORD_DATA_DIR";

/// What every test Phoenix is started with. Its sign-in is in a file in its
/// data folder, sealed to the Windows user, and never in the keychain: that
/// is where the user's own Discord has theirs.
pub const ARGUMENTS: [&str; 4] = ["--multi-instance", "--no-tray", "--secrets", "file"];
pub const SECRETS: &str = "secrets.dpapi";

/// Phoenix's variable for where Discord's older client keeps its data.
pub const OLD_CLIENT_DIR: &str = "DISCORD_USER_DATA_DIR";

/// An empty folder in place of the older client's. In a new data folder, and
/// whenever the older client has been used since, Phoenix takes over that
/// client's settings and signs in to every account in it: a test Phoenix
/// that was to have no account had two (2026-12-23).
pub fn no_old_client() -> Result<PathBuf> {
    let folder = files::root().join("target").join("protoncord-test").join("no-old-client");
    fs::create_dir_all(&folder).map_err(|error| format!("cannot create {}: {error}", folder.display()))?;
    Ok(folder)
}

/// Phoenix counts the starts of a build that never became stable and,
/// from the third, starts the Electron client through Discord's launcher
/// in its place: no test Phoenix, and the user's own Discord poked. Tests
/// end Phoenix before it is stable, so each start clears the count of the
/// folder it uses.
pub fn fresh_start(data: &Path) {
    let _ = fs::remove_file(data.join("boot-state"));
}

/// A data folder with no account in it: Phoenix comes up on its login page.
/// It is an error if a Phoenix before this one signed in to an account there.
pub fn signed_out_data() -> Result<PathBuf> {
    let data = files::root().join("target").join("protoncord-test").join("no-account");
    fs::create_dir_all(&data).map_err(|error| format!("cannot create {}: {error}", data.display()))?;
    if fs::read_dir(data.join("accounts")).is_ok_and(|mut accounts| accounts.next().is_some()) {
        return Err(format!("a test Phoenix that was to have no account signed in to one: see {}", data.display()));
    }
    files::replace(&data.join("accounts.json"), b"[]").map_err(|error| error.to_string())?;
    Ok(data)
}

/// The most times the tests sign the account in within [`SIGN_IN_TIME`].
const MOST_SIGN_INS: usize = 6;
const SIGN_IN_TIME: Duration = Duration::from_secs(600);

/// Waits until the tests' account has not been signed in too often of late,
/// by any checkout's tests, and counts one more. On 2026-12-23, when the
/// tests still used the user's own sign-in, Discord ended it after some
/// twenty starts in a row.
pub fn wait_to_sign_in() -> Result {
    let profile = std::env::var_os("USERPROFILE").ok_or("USERPROFILE is not set")?;
    let kept = PathBuf::from(profile).join(".protonncord").join("test-sign-ins");
    loop {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let of_late: Vec<u64> = fs::read_to_string(&kept)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse().ok())
            .filter(|at| now.saturating_sub(*at) < SIGN_IN_TIME.as_secs())
            .collect();
        if of_late.len() < MOST_SIGN_INS {
            let lines: Vec<String> = of_late.iter().chain(Some(&now)).map(u64::to_string).collect();
            return fs::create_dir_all(kept.parent().unwrap_or(&kept))
                .and_then(|()| fs::write(&kept, lines.join("\n")))
                .map_err(|error| format!("cannot write {}: {error}", kept.display()));
        }
        let wait = (SIGN_IN_TIME.as_secs() + 1).saturating_sub(now.saturating_sub(of_late[0]));
        println!("the test account has signed in {} times in ten minutes: waiting {wait} s", of_late.len());
        thread::sleep(Duration::from_secs(wait));
    }
}

/// The data folder of the tests' own Discord, for every checkout, with a
/// sign-in of its own. Nothing of the user's Discord is read for it, neither
/// its accounts nor its session: whatever becomes of a test's sign-in, the
/// user stays signed in. Phoenix also opens an account's store in one
/// process only, so sharing the user's folder would not get past loading
/// while their Discord runs.
fn own_discord() -> Result<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").ok_or("USERPROFILE is not set")?;
    let data = PathBuf::from(profile).join(".protonncord").join("test-discord");
    fs::create_dir_all(&data).map_err(|error| format!("cannot create {}: {error}", data.display()))?;
    Ok(data)
}

/// The account `data` opens on, if it is signed in to one there.
fn signed_in(data: &Path) -> Option<String> {
    let read = |name: &str| serde_json::from_slice::<Value>(&fs::read(data.join(name)).ok()?).ok();
    let active = read("session.json")?["user_id"].as_str()?.to_owned();
    let listed = read("accounts.json")?.as_array()?.iter().any(|account| account["id"] == active.as_str());
    (listed && data.join(SECRETS).is_file() && !ended(&own_log(data))).then_some(active)
}

/// What the Phoenix using `data` says of itself.
fn own_log(data: &Path) -> String {
    fs::read(data.join("logs").join("libdiscord.log")).map(|log| String::from_utf8_lossy(&log).into_owned()).unwrap_or_default()
}

/// Whether `log` has Discord ending the sign-in, and nobody in since: no
/// check starts Phoenix again then, however many are still to come.
fn ended(log: &str) -> bool {
    log.rfind("copy of the ended token") > log.rfind(READY)
}

const READY: &str = "signed in: READY";

/// `test-sign-in`: shows the tests' Discord until somebody has signed in to
/// it. Any account will do, but for the checks that write: those need one
/// in the test conversation.
pub fn sign_in() -> Result {
    let data = own_discord()?;
    if signed_in(&data).is_some() {
        println!("The tests' Discord is signed in.");
        return Ok(());
    }
    files::build()?;
    let home = files::test_home("sign-in")?;
    let before = own_log(&data).matches(READY).count();
    // Not as a test's: this one is used with the user's own mouse.
    let _phoenix = Phoenix::start(&home, &[], &data, false)?;
    println!("Sign in to the Discord that has opened. It is the tests' own, and closes when you have.");
    let deadline = Instant::now() + Duration::from_secs(900);
    while signed_in(&data).is_none() || own_log(&data).matches(READY).count() <= before {
        if Instant::now() > deadline {
            return Err("nobody signed in within 15 minutes".into());
        }
        thread::sleep(Duration::from_secs(1));
    }
    // It writes what it has just been given.
    thread::sleep(Duration::from_secs(5));
    println!("Signed in. The checks use this from now on.");
    Ok(())
}

/// The tests' Discord, signed in. `LIBDISCORD_DATA_DIR`, when already set,
/// is used as it is.
pub fn test_data() -> Result<PathBuf> {
    if let Some(given) = std::env::var_os(DATA_DIR) {
        return Ok(given.into());
    }
    let data = own_discord()?;
    if signed_in(&data).is_none() {
        return Err("nobody is signed in to the tests' Discord, which never uses yours: run `cargo xtask test-sign-in` once".into());
    }
    // A window as large as the screen, as the checks were written for: a
    // new folder's is small, and less of each page fits in it.
    let prefs = data.join("device_prefs.json");
    let mut saved: Value =
        fs::read(&prefs).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_else(|| serde_json::json!({}));
    if saved.is_object() && saved[WINDOW_STATE] != WINDOW_MAXIMIZED {
        saved[WINDOW_STATE] = Value::String(WINDOW_MAXIMIZED.to_owned());
        let bytes = serde_json::to_vec(&saved).map_err(|error| error.to_string())?;
        files::replace(&prefs, &bytes).map_err(|error| format!("cannot write {}: {error}", prefs.display()))?;
    }
    Ok(data)
}

/// Where Phoenix keeps its window's place, and the place the tests give it.
const WINDOW_STATE: &str = "desktop.window_state";
const WINDOW_MAXIMIZED: &str = r#"{"x":0.0,"y":0.0,"width":1296.0,"height":808.0,"maximized":true,"minimized":false}"#;

impl Drop for Phoenix {
    fn drop(&mut self) {
        stop(self.pid);
    }
}

/// Stops the test Phoenix and the Phoenix processes it started: Phoenix
/// relaunches itself, so the PID the launcher reports may have exited while
/// its child keeps the test home open.
pub fn stop(pid: u32) {
    for pid in std::iter::once(pid).chain(phoenix_descendants(pid)) {
        // SAFETY: the handle only terminates a test process and is closed.
        unsafe {
            if let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(process, 1);
                let _ = CloseHandle(process);
            }
        }
    }
}

/// Every process, as its ID, its parent's and its executable's name.
fn processes() -> Vec<(u32, u32, String)> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut processes = Vec::new();
    // SAFETY: the snapshot is walked with a correctly sized entry and closed.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let length = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
            processes.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    processes
}

/// The processes called `name` that `parent` started.
pub fn children(parent: u32, name: &str) -> Vec<u32> {
    processes()
        .into_iter()
        .filter(|(_, of, called)| *of == parent && called.eq_ignore_ascii_case(name))
        .map(|(pid, ..)| pid)
        .collect()
}

/// Phoenix executables descended from `root`; nothing else is matched.
fn phoenix_descendants(root: u32) -> Vec<u32> {
    let processes = processes();
    let mut found = Vec::new();
    let mut parents = vec![root];
    while let Some(parent) = parents.pop() {
        for (pid, ppid, name) in &processes {
            if *ppid == parent
                && *pid != root
                && !found.contains(pid)
                && (name.eq_ignore_ascii_case("Discord.exe")
                    || name.eq_ignore_ascii_case("DiscordDevelopment.exe")
                    || name.eq_ignore_ascii_case("DiscordCanary.exe")
                    || name.eq_ignore_ascii_case("DiscordPTB.exe")
                    || name.starts_with("Discord Phoenix")
                    || name.starts_with("Discord Development"))
            {
                found.push(*pid);
                parents.push(*pid);
            }
        }
    }
    found
}

pub fn set_enabled(plugin: &Path, enabled: bool) -> Result {
    let path = plugin.join("plugin.json");
    let mut manifest: Value = serde_json::from_str(
        &fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?,
    )
    .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
    manifest["enabled"] = Value::Bool(enabled);
    let bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
    files::replace(&path, &bytes)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Installs and enables the tests' diagnostics plugin in a test home.
pub fn install_diagnostics(home: &Path) -> Result<PathBuf> {
    let plugin = crate::install::install_plugin(
        &files::root()
            .join("xtask")
            .join("fixtures")
            .join("diagnostics"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    Ok(plugin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_discord_ended_is_none_until_the_next() {
        assert!(!ended(""));
        assert!(!ended("signed in: READY"));
        assert!(ended("signed in: READY\naccounts: deleted the switcher's copy of the ended token"));
        assert!(!ended("deleted the switcher's copy of the ended token\nsigned in: READY"));
    }

    #[test]
    #[ignore = "requires the bundled release plugin DLLs"]
    fn bundled_defaults_and_upgrade_preferences() {
        let home = files::test_home(&format!("plugin-defaults-{}", std::process::id())).unwrap();
        let mut sources: Vec<PathBuf> = fs::read_dir(files::root().join("native/plugins"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.join("plugin.json").is_file())
            .collect();
        sources.sort();
        assert!(!sources.is_empty(), "no bundled plugins");
        for source in sources {
            let name = source.file_name().unwrap().to_string_lossy().into_owned();
            let install =
                || crate::install::install_plugin(&source, &home.join("plugins")).unwrap();
            let plugin = install();
            let path = plugin.join("plugin.json");
            let saved = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved()["enabled"], false, "{name} fresh install");
            for enabled in [true, false] {
                set_enabled(&plugin, enabled).unwrap();
                install();
                assert_eq!(saved()["enabled"], enabled, "{name} upgrade");
            }
            let mut legacy = saved();
            legacy.as_object_mut().unwrap().remove("enabled");
            fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
            install();
            assert_eq!(saved()["enabled"], true, "{name} legacy upgrade");
        }
        let diagnostics = install_diagnostics(&home).unwrap();
        set_enabled(&diagnostics, false).unwrap();
        install_diagnostics(&home).unwrap();
        let manifest: Value =
            serde_json::from_slice(&fs::read(diagnostics.join("plugin.json")).unwrap()).unwrap();
        assert_eq!(manifest["enabled"], true, "diagnostics test home opts in");
        fs::remove_dir_all(home).unwrap();
    }
}
