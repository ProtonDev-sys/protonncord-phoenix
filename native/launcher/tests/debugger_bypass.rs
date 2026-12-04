#![cfg(windows)]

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
        assert!(
            absolute.starts_with(&temp),
            "refusing to remove a non-temporary test tree"
        );
        let _ = fs::remove_dir_all(&absolute);
    }
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.is_file() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(path.is_file(), "fixture did not reach its entry point");
}

#[test]
fn debugger_creation_detaches_and_runs_the_exact_image() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tree = TestTree(std::env::temp_dir().join(format!(
        "protoncord-debugger-bypass-{}-{nonce}",
        std::process::id()
    )));
    let local = tree.0.join("Local");
    let runtime = local.join("ProtonnCord").join("runtime").join("test");
    let app = local.join("DiscordPhoenix").join("app");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&app).unwrap();

    let target = app.join("Discord.exe");
    fs::copy(env!("CARGO_BIN_EXE_protoncord-router-fixture"), &target).unwrap();
    let host = runtime.join("winhttp.dll");
    let windows = std::env::var_os("WINDIR").expect("WINDIR is set");
    fs::copy(
        PathBuf::from(windows).join("System32").join("winhttp.dll"),
        &host,
    )
    .unwrap();
    let output = tree.0.join("fixture.json");

    let status = Command::new(env!("CARGO_BIN_EXE_protoncord"))
        .arg("--ifeo")
        .arg(&host)
        .arg(&target)
        .args(["--hello", "world"])
        .env("LOCALAPPDATA", &local)
        .env("PROTONCORD_FIXTURE_OUTPUT", &output)
        .env("PROTONCORD_FIXTURE_EXPECT_MODULE", "winhttp.dll")
        .env("PROTONCORD_FIXTURE_SLEEP_MS", "100")
        .status()
        .unwrap();
    assert!(status.success(), "router exited with {status}");
    wait_for(&output);
    let report: serde_json::Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(report["args"], serde_json::json!(["--hello", "world"]));
    assert_eq!(report["expected_module"], "winhttp.dll");
    assert_eq!(report["module_loaded"], true);
    thread::sleep(Duration::from_millis(250));
}
