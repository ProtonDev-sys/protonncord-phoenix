//! `ProtonnCord-Setup.exe`: installs, updates and uninstalls ProtonnCord
//! for Discord Phoenix.
//!
//! Run by itself it asks before doing anything. `--quiet` installs
//! without a window, still asking Windows for an administrator if the
//! route needs one; `--update` is what the launcher runs for an update the
//! host downloaded, and never asks for anything; `--prepare` is what the
//! host runs first, while Discord is open, and changes nothing in use.
//! `--uninstall` is what Windows' list of installed apps runs.

#![windows_subsystem = "windows"]

use protoncord_installer::{
    install::{self, Options, Places, Route, SETUP},
    latest,
    payload::Payload,
    registered,
};
use std::{
    env, fs,
    io::Write,
    process::{Command, ExitCode},
    ptr::{null, null_mut},
};
use windows_sys::Win32::UI::Controls::{
    TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TD_ERROR_ICON, TD_INFORMATION_ICON, TDF_ALLOW_DIALOG_CANCELLATION,
    TaskDialogIndirect,
};

const TITLE: &str = "ProtonnCord Setup";
/// What closing a dialog without choosing comes back as.
const CLOSED: i32 = 2;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Shows a dialog and returns the button pressed, by its place in
/// `buttons` from 0, and whether `tick` was ticked. `None` when it was
/// closed without one; the last button is the one that changes nothing, so
/// callers treat both alike.
fn ask(error: bool, heading: &str, text: &str, buttons: &[&str], tick: Option<&str>) -> (Option<usize>, bool) {
    const FIRST: i32 = 100;
    let (title, heading, text) = (wide(TITLE), wide(heading), wide(text));
    let labels: Vec<Vec<u16>> = buttons.iter().map(|label| wide(label)).collect();
    let buttons: Vec<TASKDIALOG_BUTTON> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| TASKDIALOG_BUTTON { nButtonID: FIRST + index as i32, pszButtonText: label.as_ptr() })
        .collect();
    let tick = tick.map(wide);
    let mut config = TASKDIALOGCONFIG::default();
    config.cbSize = size_of::<TASKDIALOGCONFIG>() as u32;
    config.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION;
    config.pszWindowTitle = title.as_ptr();
    config.Anonymous1.pszMainIcon = if error { TD_ERROR_ICON } else { TD_INFORMATION_ICON };
    config.pszMainInstruction = heading.as_ptr();
    config.pszContent = if text.len() > 1 { text.as_ptr() } else { null() };
    config.cButtons = buttons.len() as u32;
    config.pButtons = buttons.as_ptr();
    config.nDefaultButton = FIRST;
    config.pszVerificationText = tick.as_ref().map_or(null(), |tick| tick.as_ptr());
    let (mut pressed, mut ticked) = (CLOSED, 0);
    // SAFETY: every string and the buttons outlive the call; the dialog
    // writes only the two results.
    let shown = unsafe { TaskDialogIndirect(&config, &mut pressed, null_mut(), &mut ticked) };
    let pressed = (shown >= 0 && pressed >= FIRST).then(|| (pressed - FIRST) as usize);
    (pressed, ticked != 0)
}

fn tell(error: bool, heading: &str, text: &str) {
    ask(error, heading, text, &["Close"], None);
}

fn own_image() -> Result<Vec<u8>, String> {
    env::current_exe()
        .and_then(fs::read)
        .map_err(|error| format!("cannot read the setup program: {error}"))
}

/// What this program carries to install, or `None` if built as a thin bootstrapper.
fn embedded_payload() -> Result<Option<Payload>, String> {
    Payload::unpack_owned(own_image()?)
}

fn payload() -> Result<Payload, String> {
    embedded_payload()?.ok_or_else(|| {
        "This setup program carries nothing to install and could not fetch the latest release."
            .into()
    })
}

/// Checks GitHub Releases for a newer signed setup program and, if found,
/// runs it with `--no-self-update` so the user always installs the latest version.
fn handoff_to_latest(arguments: &[String]) -> Option<Result<ExitCode, String>> {
    let embedded = own_image().and_then(|image| Payload::embedded_version(&image)).ok().flatten();
    let latest::Downloaded { release, bytes } = match latest::fetch(embedded.as_deref()) {
        Ok(Some(downloaded)) => downloaded,
        Ok(None) => return None,
        // Offline or unreachable: fall back to the embedded payload when we have one.
        Err(error) => {
            return if embedded.is_some() {
                None
            } else {
                Some(Err(format!(
                    "Could not download the latest ProtonnCord release: {error}"
                )))
            };
        }
    };
    let copy = env::temp_dir().join(format!(
        "ProtonnCord-Setup-{}-{}.exe",
        release.version,
        std::process::id()
    ));
    Some((|| {
        let mut file = fs::File::create_new(&copy)
            .map_err(|error| format!("cannot stage ProtonnCord {}: {error}", release.version))?;
        let status = (|| {
            let staged = file.write_all(&bytes).and_then(|()| file.sync_all());
            drop((file, bytes));
            // Held open, so what runs is what was checked.
            let _checked = staged
                .and_then(|()| release.verified_file(&copy))
                .map_err(|error| format!("cannot stage ProtonnCord {}: {error}", release.version))?;
            Command::new(&copy)
                .arg("--no-self-update")
                .args(arguments)
                .status()
                .map_err(|error| format!("cannot start ProtonnCord {}: {error}", release.version))
        })();
        let _ = fs::remove_file(&copy);
        let code = status?.code().unwrap_or(1);
        Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
    })())
}

fn list(places: &Places, version: &str) -> Result<(), String> {
    let own = env::current_exe().map_err(|error| error.to_string())?;
    registered::add(registered::ENTRY, places, version, &own)
}

/// Installs without asking the user anything.
fn install_quietly(route: Route) -> Result<(), String> {
    let (payload, places) = (payload()?, Places::standard()?);
    install::unattended(&payload, &places, route)?;
    list(&places, &payload.version)
}

fn install_asking() -> Result<(), String> {
    let (payload, places) = (payload()?, Places::standard()?);
    if !places.phoenix.is_file() {
        tell(true, "Discord Phoenix is not installed", "Install it and start it once, then run this again.");
        return Ok(());
    }
    let version = &payload.version;
    let once = "Windows asks for permission once, to start it with Discord.";
    let chosen = match places.version() {
        None => {
            let text = format!("Plugins and themes for Discord Phoenix.\n{once}");
            // The second button here is the one that changes nothing.
            ask(false, &format!("Install ProtonnCord {version}?"), &text, &["Install", "Cancel"], None).0.filter(|&pressed| pressed == 0)
        }
        Some(installed) if installed == *version => {
            ask(false, &format!("ProtonnCord {version} is installed"), "", &["Reinstall", "Uninstall", "Close"], None).0
        }
        Some(installed) if latest::version(&installed) > latest::version(version) => {
            ask(false, &format!("Install older ProtonnCord {version}?"),
                &format!("You have {installed}. Older builds may not understand newer settings."),
                &["Downgrade", "Uninstall", "Cancel"], None).0
        }
        Some(installed) => {
            ask(false, &format!("Update ProtonnCord {installed} to {version}?"), "", &["Update", "Uninstall", "Cancel"], None).0
        }
    };
    match chosen {
        Some(0) => {}
        Some(1) => return uninstall_asking(&places),
        _ => return Ok(()),
    }
    let folder = install::apply(&payload, &places, Options { route: Route::Ask, approve: false })?;
    // While the user reads the next dialog.
    let _ = install::look_ahead(&folder, &places);
    list(&places, version)?;
    let heading = format!("ProtonnCord {version} is installed");
    let (text, start) = if install::running(&places) {
        ("Restart Discord to load it.", "Restart Discord")
    } else {
        ("It loads when Discord starts. Plugins and themes are in Discord's settings.", "Start Discord")
    };
    if ask(false, &heading, text, &[start, "Close"], None).0 == Some(0) {
        install::restart(&places)?;
    }
    Ok(())
}

/// Removes what this program installed and its place in Windows' list.
fn uninstall(places: &Places, route: Route, everything: bool, close: bool) -> Result<(), String> {
    install::remove(places, route, everything, close)?;
    registered::remove(registered::ENTRY).map_err(|error| error.to_string())?;
    let _ = fs::remove_file(places.local.join(SETUP));
    let _ = fs::remove_file(places.local.join("router-error.txt"));
    let _ = fs::remove_file(places.local.join("install.lock"));
    // Only if nothing else is in it: another ProtonnCord client may be.
    let _ = fs::remove_dir(&places.local);
    Ok(())
}

fn uninstall_asking(places: &Places) -> Result<(), String> {
    let running = install::running(places);
    let text = if running { "Discord will be restarted." } else { "" };
    let (pressed, everything) = ask(
        false,
        "Uninstall ProtonnCord?",
        text,
        &["Uninstall", "Cancel"],
        Some("Also remove plugins, themes and their data"),
    );
    if pressed != Some(0) {
        return Ok(());
    }
    uninstall(places, Route::Ask, everything, running)?;
    tell(false, "ProtonnCord was uninstalled", "");
    Ok(())
}

/// The kept setup program cannot remove itself while it runs: a copy of it
/// in the temporary folder does the uninstalling instead.
fn from_a_copy(arguments: &[String]) -> Option<Result<(), String>> {
    let (own, places) = (env::current_exe().ok()?, Places::standard().ok()?);
    let kept = places.local.join(SETUP);
    if own.canonicalize().ok()? != kept.canonicalize().ok()? {
        return None;
    }
    let copy = env::temp_dir().join(format!("ProtonnCord-Uninstall-{}.exe", std::process::id()));
    Some(
        fs::copy(&own, &copy)
            .and_then(|_| Command::new(&copy).args(arguments).spawn())
            .map(drop)
            .map_err(|error| format!("cannot start uninstalling: {error}")),
    )
}

fn run(arguments: &[String]) -> Result<ExitCode, String> {
    let has = |flag: &str| arguments.iter().any(|argument| argument == flag);
    if let Some(unknown) = arguments.iter().find(|argument| {
        !["--quiet", "--update", "--prepare", "--uninstall", "--no-self-update"].contains(&argument.as_str())
    }) {
        return Err(format!("{unknown} is not something this setup program understands."));
    }
    if has("--uninstall") {
        if let Some(started) = from_a_copy(arguments) {
            return started.map(|()| ExitCode::SUCCESS);
        }
        let places = Places::standard()?;
        let res = if has("--quiet") {
            let close = install::running(&places);
            uninstall(&places, Route::Ask, false, close)
        } else {
            uninstall_asking(&places)
        };
        return res.map(|()| ExitCode::SUCCESS);
    }
    if has("--prepare") {
        return install::prepare(&payload()?, &Places::standard()?).map(|()| ExitCode::SUCCESS);
    }
    if !has("--update")
        && !has("--no-self-update")
        && let Some(handed) = handoff_to_latest(arguments)
    {
        return handed;
    }
    let res = if has("--update") {
        install_quietly(Route::Quiet)
    } else if has("--quiet") {
        install_quietly(Route::Ask)
    } else {
        install_asking()
    };
    res.map(|()| ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let silent = arguments.iter().any(|argument| ["--quiet", "--update", "--prepare"].contains(&argument.as_str()));
    match run(&arguments) {
        Ok(code) => code,
        Err(error) => {
            if !silent {
                let heading = if arguments.iter().any(|argument| argument == "--uninstall") {
                    "ProtonnCord was not uninstalled"
                } else {
                    "ProtonnCord was not installed"
                };
                tell(true, heading, &error);
            }
            ExitCode::FAILURE
        }
    }
}
