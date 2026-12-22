fn main() {
    if std::env::var_os("PROTONCORD_FIXTURE_REPORT_CONTEXT").is_some() {
        report_context();
        return;
    }
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if args == ["--phoenix-setup-quit"]
        && let Some(path) = std::env::var_os("PROTONCORD_FIXTURE_QUIT")
    {
        std::fs::write(path, "quit").unwrap();
        return;
    }
    // Standing in for Discord's launcher: it starts the build it is told
    // to with its own arguments, and ends.
    if let Some(build) = std::env::var_os("PROTONCORD_FIXTURE_START") {
        let mut build = std::process::Command::new(build);
        build.args(&args).env_remove("PROTONCORD_FIXTURE_START");
        // Held as it starts, for the test it is told of to let go.
        let held = std::env::var_os("PROTONCORD_FIXTURE_HOLD");
        #[cfg(windows)]
        if held.is_some() {
            std::os::windows::process::CommandExt::creation_flags(
                &mut build,
                windows_sys::Win32::System::Threading::CREATE_SUSPENDED,
            );
        }
        #[allow(clippy::zombie_processes, reason = "the launcher does not wait for Phoenix")]
        let started = build.spawn().unwrap();
        if let Some(path) = held {
            std::fs::write(path, started.id().to_string()).unwrap();
        }
        return;
    }
    // Standing in for a setup program run for an update: it makes the
    // runtime it is told to the current one, as installing one would.
    if args == ["--update"] {
        if let (Some(local), Some(name)) =
            (std::env::var_os("LOCALAPPDATA"), std::env::var_os("PROTONCORD_FIXTURE_UPDATE_TO"))
        {
            let current = std::path::Path::new(&local).join("ProtonnCord").join("runtime").join("current");
            std::fs::write(current, name.to_string_lossy().as_bytes()).unwrap();
        }
        return;
    }
    if let Some(path) = std::env::var_os("PROTONCORD_FIXTURE_OUTPUT") {
        let expected_module = std::env::var("PROTONCORD_FIXTURE_EXPECT_MODULE").ok();
        let report = serde_json::json!({
            "pid": std::process::id(),
            "image": std::env::current_exe().unwrap(),
            "routed": std::env::var_os("PROTONCORD_IFEO_ROUTED").is_some(),
            "args": args,
            "expected_module": expected_module,
            "module_loaded": expected_module.as_deref().is_none_or(module_loaded),
        });
        let _ = std::fs::write(path, serde_json::to_vec(&report).unwrap());
    }
    if let Some(path) = std::env::var_os("PROTONCORD_FIXTURE_WAIT_FOR_QUIT") {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !std::path::Path::new(&path).is_file() {
            assert!(std::time::Instant::now() < deadline, "no clean quit request");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        std::fs::write(path, "flushed").unwrap();
        return;
    }
    let sleep = std::env::var("PROTONCORD_FIXTURE_SLEEP_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(15_000);
    std::thread::sleep(std::time::Duration::from_millis(sleep));
}

#[cfg(windows)]
fn module_loaded(name: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let name = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    // SAFETY: `name` is a live NUL-terminated UTF-16 string.
    unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr())
            != std::ptr::null_mut()
    }
}

#[cfg(not(windows))]
fn module_loaded(_: &str) -> bool {
    false
}

fn report_context() {
    use std::io::Read;

    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let context = serde_json::json!({
        "pid": std::process::id(),
        "image": std::env::current_exe().unwrap(),
        "peb_image": own_peb_image(),
        "args": std::env::args().skip(1).collect::<Vec<_>>(),
        "cwd": std::env::current_dir().unwrap(),
        "environment": std::env::var("PROTONCORD_FIXTURE_VALUE").unwrap(),
        "stdin": input,
    });
    serde_json::to_writer(std::io::stdout(), &context).unwrap();
    eprintln!("fixture context recorded");
}

#[cfg(windows)]
fn own_peb_image() -> std::path::PathBuf {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::{
        Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation},
        Win32::System::Threading::{GetCurrentProcess, PROCESS_BASIC_INFORMATION},
    };

    let mut info = PROCESS_BASIC_INFORMATION::default();
    let size = size_of_val(&info) as u32;
    let mut returned = 0;
    // Query only this fixture. Its process parameters live in this address space.
    let status = unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size,
            &mut returned,
        )
    };
    assert!(
        status >= 0,
        "process information query failed ({status:#x})"
    );
    assert_eq!(returned, size);
    let peb = unsafe { info.PebBaseAddress.as_ref() }.unwrap();
    let params = unsafe { peb.ProcessParameters.as_ref() }.unwrap();
    let image = &params.ImagePathName;
    assert!(
        !image.Buffer.is_null() && image.Length <= image.MaximumLength && image.Length % 2 == 0
    );
    // UNICODE_STRING counts bytes and does not require a trailing NUL.
    let units = unsafe { std::slice::from_raw_parts(image.Buffer, usize::from(image.Length) / 2) };
    OsString::from_wide(units).into()
}

#[cfg(not(windows))]
fn own_peb_image() -> Option<std::path::PathBuf> {
    None
}
