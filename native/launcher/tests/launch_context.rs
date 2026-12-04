use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

#[test]
fn exact_fixture_path_and_launch_context() {
    let image = Path::new(env!("CARGO_BIN_EXE_protoncord-router-fixture"));
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let args = [
        "",
        "日本語 🦀",
        r#"a "quoted" argument"#,
        "space and slash\\",
    ];
    let mut child = Command::new(image)
        .args(args)
        .current_dir(&cwd)
        .env("PROTONCORD_FIXTURE_REPORT_CONTEXT", "1")
        .env("PROTONCORD_FIXTURE_VALUE", "café 星")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    child
        .stdin
        .take()
        .unwrap()
        .write_all("input Ω".as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{:?}", output.stderr);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim_end(),
        "fixture context recorded"
    );

    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pid"], pid);
    assert_eq!(Path::new(report["image"].as_str().unwrap()), image);
    #[cfg(windows)]
    assert_eq!(report["peb_image"], report["image"]);
    assert_eq!(Path::new(report["cwd"].as_str().unwrap()), cwd);
    assert_eq!(report["args"], serde_json::json!(args));
    assert_eq!(report["environment"], "café 星");
    assert_eq!(report["stdin"], "input Ω");
}
