//! `smoke` and `startup-time`.

use crate::{
    files::{self, Result},
    phoenix::{self, Phoenix, set_enabled},
    screen,
};
use std::{
    fs,
    process::Command,
    thread,
    time::{Duration, Instant},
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
    if let Some(prepared) = phoenix
        .log()
        .lines()
        .find(|line| line.contains("prepared Phoenix"))
    {
        println!("{}", prepared.split("] ").nth(1).unwrap_or(prepared));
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

/// Times how long Phoenix takes to show its window, started directly and
/// through ProtonnCord.
pub fn startup_time(runs: usize) -> Result {
    files::build()?;
    let home = files::test_home("startup-time")?;
    let mut results: Vec<(&str, Vec<u128>)> =
        vec![("Phoenix", Vec::new()), ("ProtonnCord", Vec::new())];
    for run in 0..runs {
        for (mode, times) in &mut results {
            let clock = Instant::now();
            let pid = if *mode == "Phoenix" {
                let data = phoenix::test_data()?;
                phoenix::fresh_start(&data);
                Command::new(files::phoenix()?)
                    .args(["--multi-instance", "--no-tray"])
                    .env(phoenix::DATA_DIR, data)
                    .spawn()
                    .map_err(|error| error.to_string())?
                    .id()
            } else {
                let phoenix = Phoenix::launch(&home, &[])?;
                let pid = phoenix.pid;
                std::mem::forget(phoenix);
                pid
            };
            let shown = screen::wait_for_window(pid, Duration::from_secs(60));
            let elapsed = clock.elapsed().as_millis();
            phoenix::stop(pid);
            shown?;
            println!("run {} {mode}: {elapsed} ms", run + 1);
            times.push(elapsed);
            thread::sleep(Duration::from_secs(2));
        }
    }
    for (mode, mut times) in results {
        times.sort_unstable();
        println!("{mode}: median {} ms", times[times.len() / 2]);
    }
    Ok(())
}
