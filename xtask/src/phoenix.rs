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
    /// in as the account the checks act as.
    pub fn launch(home: &Path, environment: &[(&str, &str)]) -> Result<Self> {
        let data = test_data()?;
        wait_to_sign_in()?;
        Self::launch_with(home, environment, &data)
    }

    /// The same, signed in to no account: for a check that needs none.
    pub fn launch_signed_out(home: &Path, environment: &[(&str, &str)]) -> Result<Self> {
        Self::launch_with(home, environment, &signed_out_data()?)
    }

    fn launch_with(home: &Path, environment: &[(&str, &str)], data: &Path) -> Result<Self> {
        let launcher = files::release().join("protoncord.exe");
        // A check may give Phoenix a data folder of its own.
        let used = environment
            .iter()
            .find(|(name, _)| *name == DATA_DIR)
            .map_or_else(|| data.to_owned(), |(_, folder)| PathBuf::from(folder));
        fresh_start(&used);
        let output = Command::new(&launcher)
            .args([
                "--home",
                &home.to_string_lossy(),
                "--",
                "--multi-instance",
                "--no-tray",
            ])
            // Posted mouse input counts as the mouse's own.
            .env("PROTONCORD_TEST_INPUT", "1")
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

/// A data folder of the test Phoenix's own, under `target`. Phoenix opens an
/// account's store in one process only ("account … is open in another
/// process"), so a test Phoenix sharing the user's folder never gets past
/// loading while their Discord runs. The sign-in itself is in the system's
/// keychain, not in the folder: the list of accounts, and which of them is
/// the active one, is all a new folder needs to come up signed in. The
/// folder is kept between tests, as a cache.
///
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

/// Waits until the account has not been signed in too often of late, by any
/// checkout's tests, and counts one more. On 2026-12-23 a check that started
/// Phoenix twenty times in a few minutes was followed by Discord ending the
/// account's session, on every client of the user's: it is their account.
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

/// `LIBDISCORD_DATA_DIR`, when already set, is used as it is.
pub fn test_data() -> Result<PathBuf> {
    if let Some(given) = std::env::var_os(DATA_DIR) {
        return Ok(given.into());
    }
    let data = files::root().join("target").join("protoncord-test").join("phoenix-data");
    fs::create_dir_all(&data).map_err(|error| format!("cannot create {}: {error}", data.display()))?;
    // The installed Phoenix's list of accounts: beside its `app` folder in
    // a Phoenix of its own (`<data>\app\<executable>`), and in the roaming
    // `discord\phoenix` folder in Discord's install, whose other data is in
    // the local one.
    let beside = files::phoenix()?
        .ancestors()
        .nth(2)
        .ok_or("the installed Phoenix has no data folder")?
        .join("accounts.json");
    let roaming = std::env::var_os("APPDATA")
        .map(|roaming| PathBuf::from(roaming).join("discord").join("phoenix").join("accounts.json"));
    let installed = std::iter::once(beside.clone()).chain(roaming).find(|path| path.is_file()).unwrap_or(beside);
    let accounts = data.join("accounts.json");
    // The account the installed Phoenix opens on, which the checks act as.
    let opened = fs::read(installed.with_file_name("session.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|session| session["user_id"].as_str().map(str::to_owned));
    // Copied each time: the user may have signed in to another account.
    // Only that account is listed: since 2.0.101989 Phoenix signs every
    // listed account in at the start, and the first session the host finds
    // may then be another account's, which cannot open the test DM.
    match fs::read(&installed) {
        Ok(bytes) => {
            let only = serde_json::from_slice::<Vec<Value>>(&bytes).ok().and_then(|listed| {
                let one: Vec<&Value> =
                    listed.iter().filter(|account| account["id"].as_str() == opened.as_deref()).take(1).collect();
                (!one.is_empty()).then(|| serde_json::to_vec(&one).ok()).flatten()
            });
            files::replace(&accounts, only.as_deref().unwrap_or(&bytes))
                .map_err(|error| format!("cannot write {}: {error}", accounts.display()))?
        }
        Err(error) if accounts.is_file() => {
            eprintln!("keeping the test Phoenix's accounts: cannot read {}: {error}", installed.display());
        }
        Err(error) => {
            return Err(format!(
                "Phoenix has no signed-in account to test with: cannot read {}: {error}",
                installed.display()
            ));
        }
    }
    // Which of the accounts the window opens on: without it Phoenix signs
    // the account in in the background and shows "Choose an account".
    let active = opened.or_else(|| {
        let listed: Value = serde_json::from_slice(&fs::read(&accounts).ok()?).ok()?;
        listed[0]["id"].as_str().map(str::to_owned)
    });
    if let Some(active) = active {
        let session = data.join("session.json");
        let bytes = serde_json::to_vec(&serde_json::json!({ "user_id": active })).map_err(|error| error.to_string())?;
        files::replace(&session, &bytes).map_err(|error| format!("cannot write {}: {error}", session.display()))?;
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
