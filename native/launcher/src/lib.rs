//! Starts Discord Phoenix with the ProtonCord runtime loaded. `protoncord`
//! is the console front end for scripts; `protoncordw` is the windowless one
//! that shortcuts start.

#[cfg(windows)]
mod inject;
#[cfg(windows)]
mod route_setup;
#[cfg(windows)]
mod update;

use std::{env, path::PathBuf, process::ExitCode};

const USAGE: &str = "\
Usage: protoncord [launch] [--phoenix <Discord.exe>] [--home <directory>] [--wait] [-- <Phoenix arguments>]\n\n\
Starts Discord Phoenix with the ProtonCord plugin runtime.\n\
  --phoenix <path>   Phoenix executable (default: %LOCALAPPDATA%\\DiscordPhoenix\\app\\Discord.exe)\n\
  --home <path>      Keep plugins, themes, data, logs and caches here instead of\n\
                     %APPDATA%\\ProtonnCord and %LOCALAPPDATA%\\ProtonnCord\n\
  --wait             Wait for Phoenix to exit and return its exit code";

struct Options {
    phoenix: PathBuf,
    host: Option<PathBuf>,
    home: Option<PathBuf>,
    wait: bool,
    skip_ifeo_debugger: bool,
    arguments: Vec<String>,
}

fn local_app_data() -> Result<PathBuf, String> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is not set".into())
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut phoenix = None;
    let mut home = None;
    let mut wait = false;
    let mut arguments = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "launch" if phoenix.is_none() && home.is_none() && !wait => {}
            "--phoenix" => {
                phoenix = Some(PathBuf::from(args.next().ok_or("--phoenix needs a path")?))
            }
            "--home" => home = Some(PathBuf::from(args.next().ok_or("--home needs a path")?)),
            "--wait" => wait = true,
            "--" => {
                arguments.extend(args);
                break;
            }
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let phoenix = match phoenix {
        Some(path) => path,
        None => local_app_data()?
            .join("DiscordPhoenix")
            .join("app")
            .join("Discord.exe"),
    };
    Ok(Options {
        phoenix,
        host: None,
        home,
        wait,
        skip_ifeo_debugger: false,
        arguments,
    })
}

/// The console entry point.
pub fn cli() -> ExitCode {
    #[cfg(windows)]
    {
        let arguments = env::args_os().skip(1).collect::<Vec<_>>();
        if let Some(result) = route_setup::dispatch(&arguments) {
            return match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("protoncord: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        if let Some(result) = update::restart(env::args_os().skip(1)).or_else(ifeo_route) {
            return match result {
                Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                Err(error) => {
                    eprintln!("protoncord: {error}");
                    ExitCode::FAILURE
                }
            };
        }
    }
    let options = match parse(env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            if !error.is_empty() {
                eprintln!("{error}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&options) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            eprintln!("protoncord: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The windowless entry point. Errors are shown in a message box, since
/// there is no console to print them to.
pub fn gui() -> ExitCode {
    #[cfg(windows)]
    let routed = update::restart(env::args_os().skip(1)).or_else(ifeo_route);
    #[cfg(not(windows))]
    let routed = ifeo_route();
    let result = match routed {
        Some(result) => result,
        None => parse(env::args().skip(1)).and_then(|options| run(&options)),
    };
    match result {
        Ok(code) => {
            if let Some(path) = router_error_path() {
                let _ = std::fs::remove_file(path);
            }
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Err(error) => {
            if let Some(path) = router_error_path() {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&path, format!("{error}\n"));
            }
            if env::var_os("PROTONCORD_NO_UI").is_none() {
                show_error(if error.is_empty() { USAGE } else { &error });
            }
            ExitCode::FAILURE
        }
    }
}

fn router_error_path() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|local| local.join("ProtonnCord").join("router-error.txt"))
}

fn check_ifeo_reentry(marker: Option<&std::ffi::OsStr>) -> Result<(), String> {
    if marker.is_some() {
        return Err("Phoenix launch stopped because the IFEO route was entered twice".into());
    }
    Ok(())
}

/// IFEO appends the original image and its arguments after the configured
/// debugger command: `protoncordw --ifeo <host> <Discord.exe> [args...]`.
/// `<host>` is the host library, or the file that names the runtime in use.
fn ifeo_route() -> Option<Result<u32, String>> {
    let mut args = env::args_os().skip(1);
    if args.next()?.to_string_lossy() != "--ifeo" {
        return None;
    }
    Some((|| {
        check_ifeo_reentry(env::var_os("PROTONCORD_IFEO_ROUTED").as_deref())?;
        let host = PathBuf::from(args.next().ok_or("--ifeo needs a host path")?);
        let original = PathBuf::from(args.next().ok_or("IFEO supplied no Phoenix image")?);
        let parts = original
            .components()
            .rev()
            .take(3)
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        if parts.len() != 3
            || !parts[0].eq_ignore_ascii_case("Discord.exe")
            || !parts[1].eq_ignore_ascii_case("app")
            || !parts[2].eq_ignore_ascii_case("DiscordPhoenix")
        {
            return Err("IFEO target is not the standard Discord Phoenix image".into());
        }
        let original = original.canonicalize().map_err(|e| e.to_string())?;
        let installed = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or("LOCALAPPDATA is not set")?
            .join("ProtonnCord");
        // An update that was waiting moves the runtime on before it is read.
        #[cfg(windows)]
        let host = {
            update::apply_staged(&installed);
            update::host(&host)?
        };
        let host = host.canonicalize().map_err(|e| e.to_string())?;
        let local = installed
            .join("runtime")
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !host.starts_with(&local) {
            return Err("IFEO host is outside the ProtonnCord runtime".into());
        }
        let arguments = args
            .map(|arg| {
                arg.into_string()
                    .map_err(|_| "Phoenix argument is invalid Unicode".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        // SAFETY: the single-threaded router sets the marker before creating a child.
        unsafe { env::set_var("PROTONCORD_IFEO_ROUTED", "1") };
        run(&Options {
            phoenix: original,
            host: Some(host),
            home: None,
            wait: false,
            skip_ifeo_debugger: true,
            arguments,
        })
    })())
}

#[cfg(windows)]
fn show_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, caption) = (wide(message), wide("ProtonnCord"));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

#[cfg(not(windows))]
fn show_error(message: &str) {
    eprintln!("{message}");
}

#[cfg(windows)]
fn run(options: &Options) -> Result<u32, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let host = options
        .host
        .clone()
        .unwrap_or_else(|| exe.with_file_name("protoncord_phoenix_host.dll"));
    if !host.is_file() {
        return Err(format!("missing runtime library {}", host.display()));
    }
    if !options.phoenix.is_file() {
        return Err(format!(
            "Phoenix was not found at {}",
            options.phoenix.display()
        ));
    }
    if let Some(home) = &options.home {
        std::fs::create_dir_all(home)
            .map_err(|error| format!("could not create {}: {error}", home.display()))?;
        let home = home.canonicalize().map_err(|error| error.to_string())?;
        // SAFETY: this process is single-threaded until CreateProcessW. The
        // value is inherited by the child and never read by the launcher.
        unsafe { env::set_var("PROTONCORD_HOME", &home) };
    }
    let arguments = &options.arguments;
    let running = inject::find_running(&options.phoenix).map_err(|error| error.to_string())?;
    let host_name = host
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("protoncord_phoenix_host.dll");
    let separate = arguments
        .iter()
        .any(|argument| argument == "--multi-instance");
    // A Phoenix that already has ProtonCord receives this launch through its
    // own single-instance handoff, so start Phoenix plainly and let it focus
    // that window. An explicit --multi-instance always starts a new one.
    if !separate
        && let Some(&pid) = running
            .iter()
            .find(|&&pid| inject::has_module(pid, host_name))
    {
        if !options.skip_ifeo_debugger {
            std::process::Command::new(&options.phoenix)
                .args(arguments)
                .spawn()
                .map_err(|error| format!("could not hand off to Phoenix PID {pid}: {error}"))?;
            println!("Phoenix PID {pid} is already running with ProtonCord; handed off to it.");
            return Ok(0);
        }
    }
    // A second window beside an unmodified Phoenix would contend for its
    // single-instance lock, so ask for a clean start instead.
    if !options.skip_ifeo_debugger
        && !separate
        && let Some(pid) = running.first()
    {
        return Err(format!(
            "Discord Phoenix (PID {pid}) is already running without ProtonnCord. Quit it from the tray icon, then start it again."
        ));
    }
    // A launch with its own home (tests, portable runs) must load this
    // launcher's runtime; the installed IFEO route would substitute its own.
    let process = inject::launch(
        &options.phoenix,
        arguments,
        &host,
        options.skip_ifeo_debugger || options.home.is_some(),
    )
    .map_err(|error| error.to_string())?;
    println!("Phoenix PID {} started with ProtonCord.", process.id());
    if options.wait {
        process.wait().map_err(|error| error.to_string())
    } else {
        Ok(0)
    }
}

#[cfg(not(windows))]
fn run(_: &Options) -> Result<u32, String> {
    Err("ProtonCord Phoenix supports Windows only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> impl Iterator<Item = String> {
        list.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn rejects_inherited_ifeo_marker_even_when_empty() {
        assert!(check_ifeo_reentry(None).is_ok());
        for value in ["1", ""] {
            assert!(check_ifeo_reentry(Some(value.as_ref())).is_err());
        }
    }

    #[test]
    fn forwards_arguments_after_separator() {
        let options = parse(args(&[
            "launch",
            "--phoenix",
            "D.exe",
            "--home",
            "state",
            "--",
            "--multi-instance",
            "--wait",
        ]))
        .unwrap();
        assert_eq!(options.phoenix, PathBuf::from("D.exe"));
        assert_eq!(options.home, Some(PathBuf::from("state")));
        assert!(!options.wait);
        assert_eq!(options.arguments, ["--multi-instance", "--wait"]);
    }

    #[test]
    fn rejects_unknown_flags() {
        assert!(parse(args(&["--bogus"])).is_err());
    }
}
