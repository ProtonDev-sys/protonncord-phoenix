#![cfg(windows)]
//! The route as an installed ProtonnCord has it: through the file that
//! names the runtime in use, with an update that was waiting installed on
//! the way, and Discord restarted through it. A stand-in program is Discord
//! and the setup program both; nothing here touches a real one.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Tree(PathBuf);

impl Drop for Tree {
    fn drop(&mut self) {
        let temp = std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
        let absolute = self.0.canonicalize().unwrap_or_else(|_| self.0.clone());
        assert!(absolute.starts_with(&temp), "refusing to remove a non-temporary test tree");
        let _ = fs::remove_dir_all(&absolute);
    }
}

fn tree(name: &str) -> Tree {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    Tree(std::env::temp_dir().join(format!("protoncord-{name}-{}-{nonce}", std::process::id())))
}

/// A Discord that is the stand-in, where the route expects Discord to be.
fn discord(local: &Path) -> PathBuf {
    let app = local.join("DiscordPhoenix").join("app");
    fs::create_dir_all(&app).unwrap();
    let target = app.join("Discord.exe");
    fs::copy(env!("CARGO_BIN_EXE_protoncord-router-fixture"), &target).unwrap();
    target
}

fn report(path: &Path) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(report) = fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()) {
            return report;
        }
        assert!(Instant::now() < deadline, "the stand-in did not reach its entry point");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_waiting_update_is_installed_before_the_runtime_in_use_is_read() {
    let tree = tree("update-route");
    let local = tree.0.join("Local");
    let target = discord(&local);
    let installed = local.join("ProtonnCord");
    let runtime = installed.join("runtime");
    // The runtime in use has no library: starting with it would fail. The
    // update makes the other one current.
    let (old, new) = ("00000000000000aa", "00000000000000bb");
    fs::create_dir_all(runtime.join(old)).unwrap();
    fs::create_dir_all(runtime.join(new)).unwrap();
    let windows = PathBuf::from(std::env::var_os("WINDIR").expect("WINDIR is set"));
    fs::copy(windows.join("System32").join("winhttp.dll"), runtime.join(new).join("protoncord_phoenix_host.dll")).unwrap();
    fs::write(runtime.join("current"), old).unwrap();
    let updates = installed.join("updates");
    fs::create_dir_all(&updates).unwrap();
    let setup = "ProtonnCord-Setup-9.9.9.exe";
    fs::copy(env!("CARGO_BIN_EXE_protoncord-router-fixture"), updates.join(setup)).unwrap();
    fs::write(updates.join("ready.json"), format!(r#"{{"installer":"{setup}"}}"#)).unwrap();
    fs::write(updates.join("failed.txt"), "ProtonnCord-Setup-9.9.8.exe").unwrap();

    let output = tree.0.join("fixture.json");
    let status = Command::new(env!("CARGO_BIN_EXE_protoncord"))
        .arg("--ifeo")
        .arg(runtime.join("current"))
        .arg(&target)
        .arg("--hello")
        .env("LOCALAPPDATA", &local)
        .env("PROTONCORD_FIXTURE_UPDATE_TO", new)
        .env("PROTONCORD_FIXTURE_OUTPUT", &output)
        .env("PROTONCORD_FIXTURE_EXPECT_MODULE", "protoncord_phoenix_host.dll")
        .env("PROTONCORD_FIXTURE_SLEEP_MS", "100")
        .status()
        .unwrap();
    assert!(status.success(), "router exited with {status}");
    let report = report(&output);
    assert_eq!(report["args"], serde_json::json!(["--hello"]));
    assert_eq!(report["module_loaded"], true);
    assert_eq!(fs::read_to_string(runtime.join("current")).unwrap(), new);
    // Installed, so nothing of it is left waiting or marked as failed.
    assert_eq!(fs::read_dir(&updates).unwrap().count(), 0);
    thread::sleep(Duration::from_millis(250));
}

#[test]
fn restarting_ends_that_discord_and_starts_it_plainly() {
    let tree = tree("restart");
    let local = tree.0.join("Local");
    let target = discord(&local);
    let first = tree.0.join("first.json");
    let mut running = Command::new(&target)
        .env("PROTONCORD_FIXTURE_OUTPUT", &first)
        .env("PROTONCORD_FIXTURE_SLEEP_MS", "60000")
        .spawn()
        .unwrap();
    assert_eq!(report(&first)["pid"], running.id());

    // A process that is not that program is left alone, whatever its number.
    let second = tree.0.join("second.json");
    let restart = |pid: u32| {
        Command::new(env!("CARGO_BIN_EXE_protoncord"))
            .args(["--restart", &pid.to_string()])
            .arg(&target)
            .env("PROTONCORD_IFEO_ROUTED", "1")
            .env("PROTONCORD_FIXTURE_OUTPUT", &second)
            .env("PROTONCORD_FIXTURE_SLEEP_MS", "100")
            .status()
            .unwrap()
    };
    assert!(restart(std::process::id()).success());
    let other = report(&second);
    assert!(running.try_wait().unwrap().is_none(), "a restart of another process ended this one");
    assert_ne!(other["pid"], running.id());
    thread::sleep(Duration::from_millis(300));
    fs::remove_file(&second).unwrap();

    assert!(restart(running.id()).success());
    assert!(running.wait().is_ok());
    let again = report(&second);
    assert_ne!(again["pid"], running.id());
    // It starts as any Discord does, not as one already routed.
    assert_eq!(again["routed"], false);
    thread::sleep(Duration::from_millis(300));
}

#[test]
fn fast_restart_waits_for_parent_exit_loads_host_and_forwards_raw_args() {
    let tree = tree("fast-restart");
    let local = tree.0.join("Local");
    let target = discord(&local);
    let runtime = local.join("ProtonnCord").join("runtime");
    let digest = "00000000000000cc";
    fs::create_dir_all(runtime.join(digest)).unwrap();
    let windows = PathBuf::from(std::env::var_os("WINDIR").expect("WINDIR is set"));
    fs::copy(
        windows.join("System32").join("winhttp.dll"),
        runtime.join(digest).join("protoncord_phoenix_host.dll"),
    )
    .unwrap();
    fs::write(runtime.join("current"), digest).unwrap();

    // Parent process runs for 200ms then exits cleanly (simulating Phoenix Ctrl+R shutdown).
    let first = tree.0.join("first.json");
    let mut parent = Command::new(&target)
        .env("PROTONCORD_FIXTURE_OUTPUT", &first)
        .env("PROTONCORD_FIXTURE_SLEEP_MS", "200")
        .spawn()
        .unwrap();
    let parent_pid = parent.id();
    assert_eq!(report(&first)["pid"], parent_pid);

    let second = tree.0.join("second.json");
    let started = Instant::now();
    let status = Command::new(env!("CARGO_BIN_EXE_protoncord"))
        .args(["--fast-restart", &parent_pid.to_string()])
        .arg(runtime.join("current"))
        .arg(&target)
        .args(["--raw-args", "--multi-instance --hello"])
        .env("LOCALAPPDATA", &local)
        .env("ZED_RESTART_PID", parent_pid.to_string())
        .env("PROTONCORD_IFEO_ROUTED", "1")
        .env("PROTONCORD_FIXTURE_OUTPUT", &second)
        .env("PROTONCORD_FIXTURE_EXPECT_MODULE", "protoncord_phoenix_host.dll")
        .env("PROTONCORD_FIXTURE_SLEEP_MS", "100")
        .status()
        .unwrap();
    assert!(status.success(), "fast-restart exited with {status}");
    // Parent must already have exited before fast-restart resumed the child.
    assert!(parent.try_wait().unwrap().is_some(), "child resumed before parent exited");
    let child = report(&second);
    let elapsed = started.elapsed();
    assert_ne!(child["pid"], parent_pid);
    assert_eq!(child["module_loaded"], true);
    assert_eq!(child["routed"], false);
    assert_eq!(child["args"], serde_json::json!(["--multi-instance", "--hello"]));
    assert!(
        elapsed < Duration::from_secs(2),
        "fast-restart took unexpectedly long: {elapsed:?}"
    );
    thread::sleep(Duration::from_millis(200));
}
