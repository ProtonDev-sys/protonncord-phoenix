//! `smoke`, `startup-time` and `memory`.

use crate::{
    files::{self, Result},
    phoenix::{self, Phoenix, set_enabled},
    screen,
};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::CloseHandle,
    System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2},
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

const STARTUP: Duration = Duration::from_secs(60);
/// Long enough for the host's watcher to settle and reconcile.
const SWAP: Duration = Duration::from_secs(15);

pub fn run() -> Result {
    files::build()?;
    let home = files::test_home("smoke")?;
    let plugin = phoenix::install_diagnostics(&home)?;
    // Asks the diagnostics plugin to run its checks as it starts.
    let data = home.join("data").join("protoncord.diagnostics");
    fs::create_dir_all(&data).map_err(|error| error.to_string())?;
    fs::write(data.join("self-test"), b"").map_err(|error| error.to_string())?;
    let phoenix = Phoenix::launch(&home, &[("PROTONCORD_VERIFY_SIDEBAR", "1")])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    for line in [
        "Plugins, Themes and Diagnostics sidebar group",
        "verified native sidebar entries: ProtonnCord / Plugins / Themes / Diagnostics",
        // A wrench, found by name in Phoenix's own table of icons.
        "found the Developer page's icon",
        "[protoncord.diagnostics] published settings page",
        "[protoncord.diagnostics] active",
        "plugin manager is watching the plugins folder",
        // The host recognised the signed-in session in Phoenix's REST client.
        "Discord session ready for account",
    ] {
        phoenix.wait_for_log(line, 1, STARTUP)?;
    }
    for line in timeline(&home) {
        println!("{line}");
    }
    println!("Startup: settings page and sidebar verified, plugin active.");

    let loads = "[protoncord.diagnostics] active";
    let unloads = "[protoncord.diagnostics] unloaded";
    set_enabled(&plugin, false)?;
    phoenix.wait_for_log(unloads, 1, SWAP)?;
    println!("Hot swap: disabling unloaded the plugin.");
    set_enabled(&plugin, true)?;
    phoenix.wait_for_log(loads, 2, SWAP)?;
    println!("Hot swap: enabling loaded it again.");

    // A rebuilt DLL dropped over the loaded one: the folder is not locked.
    let library = plugin.join("protoncord_diagnostics.dll");
    let bytes = fs::read(&library).map_err(|error| error.to_string())?;
    thread::sleep(Duration::from_millis(1100));
    fs::write(&library, &bytes).map_err(|error| format!("the plugin's DLL is locked: {error}"))?;
    phoenix.wait_for_log(unloads, 2, SWAP)?;
    phoenix.wait_for_log(loads, 3, SWAP)?;
    println!("Hot swap: replacing the DLL reloaded the plugin.");

    let copy = home.join("plugins").join("Copy of diagnostics");
    files::copy_tree(&plugin, &copy).map_err(|error| error.to_string())?;
    phoenix.wait_for_log(
        "another plugin folder already provides protoncord.diagnostics",
        1,
        SWAP,
    )?;
    fs::remove_dir_all(&copy).map_err(|error| error.to_string())?;
    println!("Hot swap: a second folder with the same plugin was refused.");

    let moved = home.join("diagnostics.removed");
    fs::rename(&plugin, &moved)
        .map_err(|error| format!("cannot move the plugin folder: {error}"))?;
    phoenix.wait_for_log(unloads, 3, SWAP)?;
    fs::rename(&moved, &plugin).map_err(|error| error.to_string())?;
    phoenix.wait_for_log(loads, 4, SWAP)?;
    println!("Hot swap: removing the folder unloaded the plugin; restoring it loaded it.");
    Ok(())
}

/// Which Phoenix a comparison starts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum With {
    Nothing,
    ProtonnCord,
}

impl With {
    const BOTH: [Self; 2] = [Self::Nothing, Self::ProtonnCord];

    fn name(self) -> &'static str {
        match self {
            Self::Nothing => "Phoenix",
            Self::ProtonnCord => "ProtonnCord",
        }
    }

    /// Starts it, giving the process to stop with [`phoenix::stop`].
    fn start(self, home: &Path, signed_in: bool) -> Result<u32> {
        if self == Self::ProtonnCord {
            let phoenix = if signed_in { Phoenix::launch(home, &[])? } else { Phoenix::launch_signed_out(home, &[])? };
            let pid = phoenix.pid;
            // The caller stops it, once it has timed or measured it.
            std::mem::forget(phoenix);
            return Ok(pid);
        }
        let data = if signed_in { phoenix::test_data()? } else { phoenix::signed_out_data()? };
        if signed_in {
            phoenix::wait_to_sign_in()?;
        }
        phoenix::fresh_start(&data);
        let child = Command::new(files::phoenix()?)
            .args(["--multi-instance", "--no-tray"])
            .env(phoenix::DATA_DIR, data)
            .env(phoenix::OLD_CLIENT_DIR, phoenix::no_old_client()?)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| error.to_string())?;
        Ok(child.id())
    }
}

fn median(mut values: Vec<u64>) -> u64 {
    values.sort_unstable();
    values[values.len() / 2]
}

/// What the host in `home` logged about where its start's time went.
fn timeline(home: &Path) -> Vec<String> {
    fs::read_to_string(home.join("logs").join("latest.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once("[startup] ").map(|(_, said)| said))
        .filter(|said| ["prepared ", "slowest ", "memory "].iter().any(|start| said.starts_with(start)) || said.contains(" to the host"))
        .map(str::to_owned)
        .collect()
}

/// Has the launcher look at Phoenix ahead of its first start in `home`, as
/// an update of Discord or of ProtonnCord does.
fn look_ahead(home: &Path) -> Result {
    let clock = Instant::now();
    let release = files::release();
    let status = Command::new(release.join("protoncord.exe"))
        .arg("--prepare")
        .args([release.join("protoncord_phoenix_host.dll"), files::phoenix()?])
        .env("PROTONCORD_HOME", home)
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success() {
        return Err(format!("the launcher could not look at Phoenix ahead: {status}"));
    }
    println!("looked at Phoenix ahead of its first start in {} ms", clock.elapsed().as_millis());
    Ok(())
}

/// Times how long Phoenix takes to show its window, started directly and
/// through ProtonnCord. The first start of each fills Phoenix's own caches
/// and is not counted; ProtonnCord's must have been filled ahead of it.
pub fn startup_time(runs: usize) -> Result {
    files::build()?;
    let home = files::test_home("startup-time")?;
    look_ahead(&home)?;
    let mut results = With::BOTH.map(|with| (with, Vec::new()));
    for run in 0..=runs {
        for (with, times) in &mut results {
            let clock = Instant::now();
            // To no account: this starts Phoenix many times.
            let pid = with.start(&home, false)?;
            let shown = screen::wait_for_window(pid, Duration::from_secs(60));
            let elapsed = clock.elapsed().as_millis() as u64;
            // The host writes its log once the window is starting.
            thread::sleep(Duration::from_millis(500));
            phoenix::stop(pid);
            shown?;
            println!("run {run} {}: {elapsed} ms{}", with.name(), if run == 0 { ", not counted" } else { "" });
            if *with == With::ProtonnCord {
                let timeline = timeline(&home);
                for line in &timeline {
                    println!("    {line}");
                }
                if !timeline.iter().any(|line| line.contains("(Verified cache:") && line.contains(" 0 searches ")) {
                    return Err("a start had to search Phoenix, though it was looked at ahead".into());
                }
            }
            if run > 0 {
                times.push(elapsed);
            }
            thread::sleep(Duration::from_secs(2));
        }
    }
    let [(_, alone), (_, with)] = results;
    let (alone, with) = (median(alone), median(with));
    println!("Phoenix: median {alone} ms\nProtonnCord: median {with} ms, {} ms more", with as i64 - alone as i64);
    Ok(())
}

/// The memory only the process `pid` uses, committed and resident, in KiB.
fn private_memory(pid: u32) -> Option<(u64, u64)> {
    // SAFETY: the handle is only queried and closed, and the counters are as
    // large as stated.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut counters = PROCESS_MEMORY_COUNTERS_EX2 { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32, ..Default::default() };
        let read = K32GetProcessMemoryInfo(process, (&raw mut counters).cast(), counters.cb).as_bool();
        let _ = CloseHandle(process);
        read.then_some((counters.PrivateUsage as u64 / 1024, counters.PrivateWorkingSetSize as u64 / 1024))
    }
}

/// Compares the memory of Phoenix alone, of Phoenix with ProtonnCord and
/// `plugins`, and of those plugins' own processes, `SETTLED` after the
/// window shows.
pub fn memory(plugins: &[&str]) -> Result {
    const SETTLED: Duration = Duration::from_secs(40);
    const RUNS: usize = 3;
    files::build()?;
    let home = files::test_home("memory")?;
    for plugin in plugins {
        crate::catalogue::install_approved(&home, plugin)?;
    }
    let mut medians = Vec::new();
    for with in With::BOTH {
        let (mut committed, mut resident) = (Vec::new(), Vec::new());
        for run in 1..=RUNS {
            let pid = with.start(&home, true)?;
            let shown = screen::wait_for_window(pid, Duration::from_secs(60));
            thread::sleep(SETTLED);
            let phoenix = private_memory(pid);
            let sandboxes: Vec<_> = phoenix::children(pid, "protoncord-plugin.exe").into_iter().filter_map(private_memory).collect();
            phoenix::stop(pid);
            shown?;
            let (commit, set) = phoenix.ok_or("Phoenix ended before it was measured")?;
            println!("run {run} {}: {} MB committed, {} MB resident", with.name(), commit / 1024, set / 1024);
            if !sandboxes.is_empty() {
                let (commit, set) = sandboxes.iter().fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1));
                println!("    {} plugin processes: {commit} KB committed, {set} KB resident", sandboxes.len());
            }
            committed.push(commit);
            resident.push(set);
            thread::sleep(Duration::from_secs(2));
        }
        medians.push((median(committed), median(resident)));
    }
    let more = |of: fn(&(u64, u64)) -> u64| (of(&medians[1]) as i64 - of(&medians[0]) as i64) as f64 / 1024.0;
    println!("ProtonnCord in Phoenix: {:.1} MB more committed, {:.1} MB more resident", more(|one| one.0), more(|one| one.1));
    Ok(())
}
