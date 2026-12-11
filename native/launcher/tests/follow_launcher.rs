#![cfg(windows)]

//! The route on Discord's launcher: the launcher runs as it would, and the
//! Phoenix build it starts, from whichever `phoenix-<version>` folder, gets
//! the runtime.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct TestTree(PathBuf);

impl Drop for TestTree {
    fn drop(&mut self) {
        let temp = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let absolute = self.0.canonicalize().unwrap_or_else(|_| self.0.clone());
        assert!(absolute.starts_with(&temp), "refusing to remove a non-temporary test tree");
        // The fixture Phoenix may still be ending.
        for _ in 0..50 {
            if fs::remove_dir_all(&absolute).is_ok() || !absolute.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.is_file() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(path.is_file(), "the fixture Phoenix did not reach its entry point");
}

/// Routes a start of a fixture launcher in a fixture install of Discord with
/// `arguments`, and returns what the fixture Phoenix it started reported.
fn follow(name: &str, build: &str, arguments: &[&str]) -> serde_json::Value {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let tree = TestTree(std::env::temp_dir().join(format!("protoncord-{name}-{}-{nonce}", std::process::id())));
    let local = tree.0.join("Local");
    let runtime = local.join("ProtonnCord").join("runtime").join("test");
    let discord = local.join("Discord");
    let phoenix = discord.join(build).join("Discord.exe");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(phoenix.parent().unwrap()).unwrap();
    let launcher = discord.join("Discord.exe");
    fs::copy(env!("CARGO_BIN_EXE_protoncord-router-fixture"), &launcher).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_protoncord-router-fixture"), &phoenix).unwrap();
    let host = runtime.join("winhttp.dll");
    let windows = std::env::var_os("WINDIR").expect("WINDIR is set");
    fs::copy(PathBuf::from(windows).join("System32").join("winhttp.dll"), &host).unwrap();
    let output = tree.0.join("fixture.json");

    let status = Command::new(env!("CARGO_BIN_EXE_protoncord"))
        .arg("--ifeo-launcher")
        .arg(&host)
        .arg(&launcher)
        .args(arguments)
        .env("LOCALAPPDATA", &local)
        .env("PROTONCORD_FIXTURE_START", &phoenix)
        .env("PROTONCORD_FIXTURE_OUTPUT", &output)
        .env("PROTONCORD_FIXTURE_EXPECT_MODULE", "winhttp.dll")
        .env("PROTONCORD_FIXTURE_SLEEP_MS", "100")
        .status()
        .unwrap();
    assert!(status.success(), "router exited with {status}");
    wait_for(&output);
    thread::sleep(Duration::from_millis(100));
    serde_json::from_slice(&fs::read(&output).unwrap()).unwrap()
}

#[test]
fn the_build_the_launcher_starts_gets_the_runtime() {
    let report = follow("follow-launcher", "phoenix-2.0.101321", &["--url", "--", "discord://-/channels/@me"]);
    assert_eq!(report["args"], serde_json::json!(["--url", "--", "discord://-/channels/@me"]));
    assert_eq!(report["module_loaded"], true);
}

#[test]
fn a_build_after_an_update_gets_it_too() {
    let report = follow("follow-update", "phoenix-2.1.0", &[]);
    assert_eq!(report["module_loaded"], true);
}

#[test]
fn phoenixs_helpers_are_left_alone() {
    let report = follow("follow-helper", "phoenix-2.0.101321", &["--type=gpu-process"]);
    assert_eq!(report["args"], serde_json::json!(["--type=gpu-process"]));
    assert_eq!(report["module_loaded"], false);
}

#[test]
fn only_discords_launcher_is_followed() {
    let status = Command::new(env!("CARGO_BIN_EXE_protoncord"))
        .args(["--ifeo-launcher", r"C:\nowhere\current", r"C:\Elsewhere\Discord.exe"])
        .status()
        .unwrap();
    assert!(!status.success());
}
