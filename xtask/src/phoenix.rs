//! A separate Phoenix for tests, started through the built launcher.

use crate::files::{self, Result};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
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
    /// Starts Phoenix with ProtonnCord, keeping everything in `home`.
    pub fn launch(home: &Path, environment: &[(&str, &str)]) -> Result<Self> {
        let launcher = files::release().join("protoncord.exe");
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

/// Phoenix executables descended from `root`; nothing else is matched.
fn phoenix_descendants(root: u32) -> Vec<u32> {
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
