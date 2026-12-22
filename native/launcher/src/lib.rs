//! Starts Discord Phoenix with the ProtonCord runtime loaded. `protoncord`
//! is the console front end for scripts; `protoncordw` is the windowless one
//! that shortcuts start.

#[cfg(windows)]
mod follow;
#[cfg(windows)]
mod inject;
#[cfg(windows)]
mod route_setup;
#[cfg(windows)]
mod update;

use protoncord_hook::location;
use std::{
    env,
    path::{Path, PathBuf},
    process::ExitCode,
};

const USAGE: &str = "\
Usage: protoncord [launch] [--phoenix <Discord.exe>] [--home <directory>] [--wait] [-- <Phoenix arguments>]\n\n\
Starts Discord Phoenix with the ProtonCord plugin runtime.\n\
  --phoenix <path>   Phoenix executable (default: the build Discord's launcher starts,\n\
                     else %LOCALAPPDATA%\\DiscordPhoenix\\app\\Discord.exe)\n\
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

/// How long a route on Discord's launcher follows it before letting it
/// carry on alone. The launcher may update Discord before it starts Phoenix.
#[cfg(windows)]
const LONGEST_FOLLOW: std::time::Duration = std::time::Duration::from_secs(300);

pub(crate) fn is_phoenix_executable(name: &str) -> bool {
    location::is_executable(name)
}

/// The Phoenix Discord's launcher starts, else the standalone build's.
fn default_phoenix(local: &Path) -> PathBuf {
    location::installed_in(local)
        .unwrap_or_else(|| local.join("DiscordPhoenix").join("app").join("Discord.exe"))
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
        None => default_phoenix(&local_app_data()?),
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
        if let Some(result) = update::restart(env::args_os().skip(1))
            .or_else(|| update::prepare(env::args_os().skip(1)))
            .or_else(ifeo_route)
            .or_else(ifeo_launcher_route)
        {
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
    let routed = update::restart(env::args_os().skip(1))
        .or_else(|| update::prepare(env::args_os().skip(1)))
        .or_else(ifeo_route)
        .or_else(ifeo_launcher_route);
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

/// IFEO appends the original image and its arguments after the configured
/// debugger command: `protoncordw --ifeo <host> <Discord.exe> [args...]`.
/// `<host>` is the host library, or the file that names the runtime in use.
///
/// Phoenix starts itself again (Ctrl+R, updates, restarts), and each start
/// comes back through here, from a Phoenix this route started. What stops
/// the route from running itself is in `inject::launch`: Phoenix is created
/// as this process's debuggee, so Windows skips the IFEO entry, and it is
/// checked to be Phoenix while still suspended.
fn is_subprocess_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper == "DISCORD_DESKTOP_CRASH_HANDLER"
        || upper == "CRASH_REPORTER"
        || upper == "CRASH_PARENT"
        || upper.ends_with("_CRASH_REPORTER")
        || upper.ends_with("_CRASH_PARENT")
        || upper.ends_with("_CRASH_REPORTER_READY")
        || upper.ends_with("_MEDIA_PROCESS")
}

/// Whether this launch is a Phoenix helper subprocess (crash handler,
/// out-of-process media engine, Chromium/CEF `--type=...`, or maintenance helper)
/// that must run unmodified without injecting the ProtonnCord host DLL.
pub(crate) fn is_phoenix_subprocess(arguments: &[String]) -> bool {
    env::vars_os().any(|(key, _)| key.to_str().is_some_and(is_subprocess_env)) || is_helper(arguments)
}

/// Whether Phoenix started with `arguments` is one of its helpers.
fn is_helper(arguments: &[String]) -> bool {
    arguments.iter().any(|arg| {
        arg.starts_with("--type=")
            || matches!(
                arg.as_str(),
                "discord-media"
                    | "discord-media-video"
                    | "--pipe"
                    | "--video-pipe"
                    | "--phoenix-swap-helper"
                    | "--phoenix-setup-quit"
                    | "--print-voice-engine"
                    | "--uninstall"
            )
    })
}

/// The runtime library a route names, read after any update that was
/// waiting is installed, and only from inside the installed runtime.
fn routed_host(named: PathBuf) -> Result<PathBuf, String> {
    let installed = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or("LOCALAPPDATA is not set")?
        .join("ProtonnCord");
    // An update that was waiting moves the runtime on before it is read.
    #[cfg(windows)]
    let named = {
        update::apply_staged(&installed);
        update::host(&named)?
    };
    let host = named.canonicalize().map_err(|e| e.to_string())?;
    let local = installed
        .join("runtime")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !host.starts_with(&local) {
        return Err("IFEO host is outside the ProtonnCord runtime".into());
    }
    Ok(host)
}

fn utf8_arguments(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Vec<String>, String> {
    args.map(|arg| {
        arg.into_string()
            .map_err(|_| "Phoenix argument is invalid Unicode".to_owned())
    })
    .collect()
}

/// `path` without the `\\?\` that `canonicalize` puts before a drive.
fn plain_path(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => PathBuf::from(plain),
        _ => path,
    }
}

fn ifeo_route() -> Option<Result<u32, String>> {
    let mut args = env::args_os().skip(1);
    if args.next()?.to_string_lossy() != "--ifeo" {
        return None;
    }
    Some((|| {
        let host = PathBuf::from(args.next().ok_or("--ifeo needs a host path")?);
        let original = PathBuf::from(args.next().ok_or("IFEO supplied no Phoenix image")?);
        if !location::is_phoenix_image(&original) {
            return Err("IFEO target is not an installed Discord Phoenix image".into());
        }
        let original = original.canonicalize().map_err(|e| e.to_string())?;
        let host = routed_host(host)?;
        let arguments = utf8_arguments(args)?;
        #[cfg(windows)]
        if is_phoenix_subprocess(&arguments) {
            let process = inject::launch_plain(&original, &arguments, true)
                .map_err(|error| error.to_string())?;
            return process.wait().map_err(|error| error.to_string());
        }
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

/// The route on the launcher of Discord's own install, which stays where it
/// is while each Discord update puts Phoenix in a new folder:
/// `protoncordw --ifeo-launcher <host> <root>\Discord.exe [args...]`. The
/// launcher runs as it would have, and the Phoenix it starts gets the
/// runtime (see `follow`).
#[cfg(windows)]
fn ifeo_launcher_route() -> Option<Result<u32, String>> {
    let mut args = env::args_os().skip(1);
    if args.next()? != "--ifeo-launcher" {
        return None;
    }
    Some((|| {
        let host = PathBuf::from(args.next().ok_or("--ifeo-launcher needs a host path")?);
        let launcher = PathBuf::from(args.next().ok_or("IFEO supplied no launcher image")?);
        if !location::is_launcher_image(&launcher) {
            return Err("IFEO target is not the launcher of Discord's own install".into());
        }
        // Started by the path it is known by, not a `\\?\` one.
        let launcher = plain_path(launcher.canonicalize().map_err(|e| e.to_string())?);
        let host = routed_host(host)?;
        let arguments = utf8_arguments(args)?;
        let followed = follow::follow(
            &launcher,
            &arguments,
            &host,
            |image, arguments| launched(&launcher, image, arguments),
            LONGEST_FOLLOW,
        )
        .map_err(|error| format!("ProtonnCord could not be loaded into Discord: {error}"))?;
        Ok(followed.exit_code.unwrap_or(0))
    })())
}

#[cfg(not(windows))]
fn ifeo_launcher_route() -> Option<Result<u32, String>> {
    None
}

/// What becomes of a process Discord's launcher starts: Phoenix from the
/// same install gets the runtime unless it is one of Phoenix's helpers, and
/// what runs from beside the launcher (its updater) is followed too.
#[cfg(windows)]
fn launched(launcher: &Path, image: &Path, arguments: &[String]) -> follow::Child {
    let same = |left: &Path, right: &Path| {
        left.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
    };
    if location::launcher_path_for(image).is_some_and(|own| same(&own, launcher)) {
        if is_helper(arguments) {
            follow::Child::Leave
        } else {
            follow::Child::Load
        }
    } else if image
        .parent()
        .zip(launcher.parent())
        .is_some_and(|(folder, root)| same(folder, root))
    {
        follow::Child::Follow
    } else {
        follow::Child::Leave
    }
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
    let host = match &options.host {
        Some(host) => host.clone(),
        None => env::current_exe()
            .map_err(|error| error.to_string())?
            .with_file_name("protoncord_phoenix_host.dll"),
    };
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
        // Whole, as it has to be for another process, and as programs take
        // one: npm, which a plugin may run in its folder, knows no `\\?\`.
        let home = plain_path(home.canonicalize().map_err(|error| error.to_string())?);
        // SAFETY: this process is single-threaded until CreateProcessW. The
        // value is inherited by the child and never read by the launcher.
        unsafe { env::set_var("PROTONCORD_HOME", &home) };
    }
    let arguments = &options.arguments;
    let separate = arguments
        .iter()
        .any(|argument| argument == "--multi-instance");
    // Skip expensive Toolhelp32 process + module snapshots when IFEO routed
    // (skip_ifeo_debugger) or explicitly launching a separate instance.
    if !options.skip_ifeo_debugger && !separate {
        let running = inject::find_running(&options.phoenix).map_err(|error| error.to_string())?;
        let host_name = host
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("protoncord_phoenix_host.dll");
        // A Phoenix that already has ProtonCord receives this launch through its
        // own single-instance handoff, so start Phoenix plainly and let it focus
        // that window. An explicit --multi-instance always starts a new one.
        if let Some(&pid) = running
            .iter()
            .find(|&&pid| inject::has_module(pid, host_name))
        {
            std::process::Command::new(&options.phoenix)
                .args(arguments)
                .spawn()
                .map_err(|error| format!("could not hand off to Phoenix PID {pid}: {error}"))?;
            println!("Phoenix PID {pid} is already running with ProtonCord; handed off to it.");
            return Ok(0);
        }
        // A second window beside an unmodified Phoenix would contend for its
        // single-instance lock, so ask for a clean start instead.
        if let Some(pid) = running.first() {
            return Err(format!(
                "Discord Phoenix (PID {pid}) is already running without ProtonnCord. Quit it from the tray icon, then start it again."
            ));
        }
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
    fn recognizes_phoenix_subprocesses() {
        assert!(is_phoenix_subprocess(&[
            "--type=gpu-process".into(),
            "--no-sandbox".into(),
        ]));
        assert!(is_phoenix_subprocess(&["--type=crashpad-handler".into()]));
        assert!(is_phoenix_subprocess(&["discord-media".into(), "--pipe".into()]));
        assert!(is_subprocess_env("DISCORD_DESKTOP_CRASH_REPORTER"));
        assert!(is_subprocess_env("DISCORD_DESKTOP_CRASH_PARENT"));
        assert!(is_subprocess_env("LIBDISCORD_MEDIA_PROCESS"));
        assert!(!is_subprocess_env("PROTONCORD_HOME"));
        assert!(!is_phoenix_subprocess(&[
            "--multi-instance".into(),
            "--no-tray".into(),
        ]));
        assert!(!is_phoenix_subprocess(&[]));
    }

    #[cfg(windows)]
    #[test]
    fn follows_discords_launcher_to_its_own_phoenix() {
        use follow::Child::{Follow, Leave, Load};
        let local = Path::new(r"C:\Users\me\AppData\Local");
        let launcher = local.join(r"Discord\Discord.exe");
        let launched = |image: &str, arguments: &[&str]| {
            let arguments = arguments.iter().map(ToString::to_string).collect::<Vec<_>>();
            launched(&launcher, &local.join(image), &arguments)
        };
        assert_eq!(launched(r"Discord\phoenix-2.0.101321\Discord.exe", &[]), Load);
        assert_eq!(launched(r"discord\PHOENIX-2.0.2\Discord.exe", &["--url", "--", "discord://-/"]), Load);
        assert_eq!(launched(r"Discord\phoenix-2.0.2\Discord.exe", &["--type=gpu-process"]), Leave);
        assert_eq!(launched(r"Discord\phoenix-2.0.2\Discord.exe", &["--phoenix-swap-helper"]), Leave);
        assert_eq!(launched(r"Discord\app-1.0.9273\Discord.exe", &[]), Leave);
        assert_eq!(launched(r"DiscordPTB\phoenix-2.0.2\DiscordPTB.exe", &[]), Leave);
        assert_eq!(launched(r"Discord\updater_bootstrap.exe", &[]), Follow);
        assert_eq!(launched(r"ProtonnCord\runtime\route\protoncordw.exe", &[]), Leave);
    }

    #[test]
    fn plain_paths_lose_only_a_drives_extended_prefix() {
        assert_eq!(plain_path(PathBuf::from(r"\\?\C:\Discord\Discord.exe")), PathBuf::from(r"C:\Discord\Discord.exe"));
        assert_eq!(plain_path(PathBuf::from(r"\\?\UNC\host\share\Discord.exe")), PathBuf::from(r"\\?\UNC\host\share\Discord.exe"));
        assert_eq!(plain_path(PathBuf::from(r"C:\Discord.exe")), PathBuf::from(r"C:\Discord.exe"));
    }

    #[test]
    fn rejects_unknown_flags() {
        assert!(parse(args(&["--bogus"])).is_err());
    }
}
