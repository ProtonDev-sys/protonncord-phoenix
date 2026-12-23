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
        ProcessStatus::{K32EnumProcessModules, K32GetModuleFileNameExW, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2},
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ},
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

/// What one plugin's process is and has used.
struct Used {
    /// The name of the plugin's library.
    plugin: String,
    committed: u64,
    resident: u64,
    /// Processor time since it started, in milliseconds.
    busy: f64,
}

/// What the plugin process `pid` is and has used so far.
fn used(pid: u32) -> Option<Used> {
    let (committed, resident) = private_memory(pid)?;
    // SAFETY: the handle is only queried and closed, and every buffer is as
    // large as stated.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?;
        let mut times = [Default::default(); 4];
        let [made, ended, kernel, user] = &mut times;
        let _ = GetProcessTimes(process, made, ended, kernel, user);
        let mut modules = [Default::default(); 256];
        let mut needed = 0;
        let _ = K32EnumProcessModules(process, modules.as_mut_ptr(), size_of_val(&modules) as u32, &mut needed);
        let loaded = (needed as usize / size_of_val(&modules[0])).min(modules.len());
        let plugin = modules[..loaded].iter().find_map(|&module| {
            let mut name = [0u16; 1024];
            let length = K32GetModuleFileNameExW(Some(process), Some(module), &mut name) as usize;
            let path = String::from_utf16_lossy(&name[..length]).to_lowercase();
            // Beside its program and Windows' own, a plugin's process has
            // loaded only the copy the host made of the plugin's library.
            let own = path.ends_with(".dll") && !path.contains(r"\windows\");
            own.then(|| std::path::Path::new(&path).file_stem().map(|stem| stem.to_string_lossy().into_owned())).flatten()
        });
        let _ = CloseHandle(process);
        let ticks = |time: windows::Win32::Foundation::FILETIME| (u64::from(time.dwHighDateTime) << 32) + u64::from(time.dwLowDateTime);
        let busy = (ticks(times[2]) + ticks(times[3])) as f64 / 10_000.0;
        Some(Used { plugin: plugin.unwrap_or_else(|| format!("process {pid}")), committed, resident, busy })
    }
}

/// Lists what each plugin's process uses, the largest first, and how busy
/// it is while nobody does anything.
fn each_plugin(phoenix: u32) {
    const WATCHED: Duration = Duration::from_secs(60);
    let look = || -> Vec<Used> { phoenix::children(phoenix, "protoncord-plugin.exe").into_iter().filter_map(used).collect() };
    let before = look();
    thread::sleep(WATCHED);
    let mut after = look();
    after.sort_by_key(|one| std::cmp::Reverse(one.committed));
    println!("{:>9} {:>9} {:>9} {:>10}  plugin", "committed", "resident", "start ms", "ms a minute");
    for one in &after {
        let was = before.iter().find(|was| was.plugin == one.plugin).map_or(0.0, |was| was.busy);
        println!("{:>6} KB {:>6} KB {:>9.0} {:>10.1}  {}", one.committed, one.resident, was, one.busy - was, one.plugin);
    }
}

/// Compares the memory of Phoenix alone, of Phoenix with ProtonnCord and
/// `plugins`, and of those plugins' own processes, `SETTLED` after the
/// window shows. The last run lists each plugin's.
pub fn memory(plugins: &[&str]) -> Result {
    const SETTLED: Duration = Duration::from_secs(40);
    const RUNS: usize = 3;
    files::build()?;
    let home = files::test_home("memory")?;
    let all: Vec<String> = if plugins == ["all"] {
        crate::pages::bundled()?.into_iter().map(|(folder, ..)| folder).filter(|folder| !crate::pages::LEFT_OFF.contains(&folder.as_str())).collect()
    } else {
        plugins.iter().map(|&plugin| plugin.to_owned()).collect()
    };
    for plugin in &all {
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
            if run == RUNS && !sandboxes.is_empty() {
                each_plugin(pid);
            }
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
