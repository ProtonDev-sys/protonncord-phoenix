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
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(report) = fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()) {
            return report;
        }
        assert!(Instant::now() < deadline, "the stand-in did not reach its entry point");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_unsigned_staged_program_cannot_replace_the_installed_runtime() {
    let tree = tree("update-route");
    let local = tree.0.join("Local");
    let target = discord(&local);
    let installed = local.join("ProtonnCord");
    let runtime = installed.join("runtime");
    // Only the installed runtime has a library. The unsigned stand-in
    // must not be allowed to switch the pointer to the other directory.
    let (old, new) = ("00000000000000aa", "00000000000000bb");
    fs::create_dir_all(runtime.join(old)).unwrap();
    fs::create_dir_all(runtime.join(new)).unwrap();
    let windows = PathBuf::from(std::env::var_os("WINDIR").expect("WINDIR is set"));
    fs::copy(windows.join("System32").join("winhttp.dll"), runtime.join(old).join("protoncord_phoenix_host.dll")).unwrap();
    fs::write(runtime.join("current"), old).unwrap();
    let updates = installed.join("updates");
    fs::create_dir_all(&updates).unwrap();
    let setup = "ProtonnCord-Setup-9.9.9.exe";
    fs::copy(env!("CARGO_BIN_EXE_protoncord-router-fixture"), updates.join(setup)).unwrap();
    fs::write(updates.join("ready.json"), format!(r#"{{"installer":"{setup}","version":"9.9.9"}}"#)).unwrap();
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
    assert_eq!(fs::read_to_string(runtime.join("current")).unwrap(), old);
    assert!(!updates.join("ready.json").exists());
    assert_eq!(fs::read_to_string(updates.join("failed.txt")).unwrap(), "ProtonnCord-Setup-9.9.8.exe");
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
fn integrated_restart_flushes_before_returning_through_the_root_launcher() {
    let tree = tree("integrated-restart");
    let root = tree.0.join("Discord");
    let build = root.join("phoenix-2.0.101321");
    fs::create_dir_all(&build).unwrap();
    let target = build.join("Discord.exe");
    let launcher = root.join("Discord.exe");
    for program in [&target, &launcher] {
        fs::copy(env!("CARGO_BIN_EXE_protoncord-router-fixture"), program).unwrap();
    }
    let first = tree.0.join("first.json");
    let next = tree.0.join("next.json");
    let quit = tree.0.join("request");
    let mut running = Command::new(&target)
        .env("PROTONCORD_FIXTURE_OUTPUT", &first)
        .env("PROTONCORD_FIXTURE_WAIT_FOR_QUIT", &quit)
        .spawn().unwrap();
    assert_eq!(report(&first)["pid"], running.id());
    let restart = |pid: u32| Command::new(env!("CARGO_BIN_EXE_protoncord"))
        .args(["--restart", &pid.to_string()])
        .arg(&target)
        .env("PROTONCORD_FIXTURE_QUIT", &quit)
        .env("PROTONCORD_FIXTURE_OUTPUT", &next)
        .env("PROTONCORD_FIXTURE_SLEEP_MS", "50")
        .status().unwrap();
    assert!(!restart(std::process::id()).success());
    assert!(!quit.exists() && !next.exists());
    assert!(restart(running.id()).success());
    assert!(running.try_wait().unwrap().unwrap().success());
    assert_eq!(fs::read_to_string(quit).unwrap(), "flushed");
    let started = report(&next);
    assert_eq!(started["image"], launcher.to_str().unwrap());
    assert_eq!(started["args"], serde_json::json!([]));
    thread::sleep(Duration::from_millis(150));
}
