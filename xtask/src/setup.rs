//! `setup-check`: runs the packaged setup program where it can change
//! nothing of the user's. `%APPDATA%` and `%LOCALAPPDATA%` are folders of
//! the test's own, with a stand-in for Discord, and every dialog is
//! closed without choosing anything: installing for real asks Windows for
//! an administrator, which no test may do. What installing does is tested
//! in `protoncord-installer`; this checks the program a user downloads.

use crate::{
    files::{self, Result},
    install, screen,
};
use protoncord_installer::install::{self as installer, Options, Places, Route};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Shell::IsUserAnAdmin,
        WindowsAndMessaging::{PostMessageW, WM_CLOSE},
    },
};

struct Check {
    setup: PathBuf,
    roaming: PathBuf,
    local: PathBuf,
    captures: PathBuf,
}

impl Check {
    fn start(&self, arguments: &[&str]) -> Result<Child> {
        Command::new(&self.setup)
            .args(arguments)
            .env("APPDATA", &self.roaming)
            .env("LOCALAPPDATA", &self.local)
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", self.setup.display()))
    }

    /// Starts the setup program, reads the dialog it shows, saves a
    /// capture of it as `name` and closes it without choosing.
    fn dialog(&self, arguments: &[&str], name: &str) -> Result<String> {
        let mut setup = self.start(arguments)?;
        let result = (|| {
            let deadline = Instant::now() + Duration::from_secs(20);
            let window = loop {
                if let Some(window) = screen::find_window_of(setup.id(), 80) {
                    break window;
                }
                if let Ok(Some(status)) = setup.try_wait() {
                    return Err(format!("the setup program ended ({status}) without showing {name}"));
                }
                if Instant::now() > deadline {
                    return Err(format!("the setup program did not show {name}"));
                }
                thread::sleep(Duration::from_millis(50));
            };
            // A dialog draws a moment after it appears.
            let mut text = String::new();
            for _ in 0..40 {
                thread::sleep(Duration::from_millis(150));
                let capture = screen::capture(window)?;
                capture.save(&self.captures.join(format!("{name}.bmp")));
                text = screen::read_text(&capture)?.into_iter().map(|line| line.text).collect::<Vec<_>>().join("\n");
                if !text.trim().is_empty() {
                    break;
                }
            }
            close(window);
            Ok(text)
        })();
        let ended = wait(&mut setup, Duration::from_secs(20));
        let text = result?;
        match ended {
            Some(0) => Ok(text),
            code => Err(format!("closing {name} without choosing ended the setup program with {code:?}")),
        }
    }
}

fn close(window: HWND) {
    // SAFETY: a posted message to a window that is the test's own.
    let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

fn wait(program: &mut Child, longest: Duration) -> Option<i32> {
    let deadline = Instant::now() + longest;
    loop {
        match program.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = program.kill();
                let _ = program.wait();
                return None;
            }
        }
    }
}

/// OCR's reading with everything but letters and digits left out.
fn loose(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

fn says(text: &str, expected: &[&str], name: &str) -> Result {
    let read = loose(text);
    match expected.iter().find(|wanted| !read.contains(&loose(wanted))) {
        None => Ok(()),
        Some(missing) => Err(format!("the {name} dialog does not say {missing:?}; it reads:\n{text}")),
    }
}

fn files_under(folder: &Path) -> usize {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| if entry.path().is_dir() { files_under(&entry.path()) } else { 1 })
        .sum()
}

pub fn check() -> Result {
    let setup = install::package()?;
    let home = files::test_home("setup")?;
    let check = Check {
        setup,
        roaming: home.join("Roaming"),
        local: home.join("Local"),
        captures: home.join("captures"),
    };
    for folder in [&check.roaming, &check.local, &check.captures] {
        fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    let places = Places {
        home: check.roaming.join("ProtonnCord"),
        local: check.local.join("ProtonnCord"),
        phoenix: check.local.join("DiscordPhoenix").join("app").join("Discord.exe"),
    };
    let version = install::version();

    // Without Discord there is nothing to install into, and it says so.
    let text = check.dialog(&[], "no-discord")?;
    says(&text, &["Discord Phoenix is not installed", "Close"], "no-discord")?;
    if files_under(&check.local) + files_under(&check.roaming) != 0 {
        return Err("the setup program wrote something before it was asked to install".into());
    }
    println!("Without Discord Phoenix the setup program says so and changes nothing.");

    // With one, it asks first; closed without an answer it installs nothing.
    fs::create_dir_all(places.phoenix.parent().expect("a folder")).map_err(|error| error.to_string())?;
    fs::copy(files::release().join("protoncord-router-fixture.exe"), &places.phoenix)
        .map_err(|error| format!("cannot make a stand-in for Discord: {error}"))?;
    let text = check.dialog(&[], "install")?;
    says(&text, &[&format!("Install ProtonnCord {version}?"), "Install", "Cancel"], "install")?;
    if places.local.exists() || places.home.exists() {
        return Err("closing the setup program's question installed something".into());
    }
    println!("It asks before installing, and closing the question installs nothing.");

    // An update never asks Windows for anything: where the route is not
    // set and cannot be without an administrator, it fails and leaves no
    // runtime in use. (An administrator's update could set it, so there
    // this is not tried.)
    // SAFETY: a query with no arguments.
    if unsafe { IsUserAnAdmin() }.as_bool() {
        println!("Running as an administrator: the update without one is not checked.");
    } else {
        let mut update = check.start(&["--update"])?;
        if wait(&mut update, Duration::from_secs(60)) != Some(1) {
            return Err("an update that could not set the route did not fail".into());
        }
        if places.installed().is_some() {
            return Err("an update that failed left its runtime in use".into());
        }
        if !places.runtime().is_dir() {
            return Err("the setup program did not unpack its runtime".into());
        }
        println!("An update that would need an administrator fails without asking, and nothing is left in use.");
        let _ = fs::remove_dir_all(&places.local);
        let _ = fs::remove_dir_all(&places.home);
    }

    // Over an install it offers what can be done with one. The install is
    // made here from the same payload, without the route.
    let own = fs::read(&check.setup).map_err(|error| error.to_string())?;
    let payload = protoncord_installer::payload::Payload::unpack(&own)?.ok_or("the setup program carries nothing")?;
    installer::apply(&payload, &places, Options { route: Route::Leave, approve: false })?;
    let text = check.dialog(&[], "installed")?;
    says(&text, &[&format!("ProtonnCord {version} is installed"), "Reinstall", "Uninstall", "Close"], "installed")?;
    let text = check.dialog(&["--uninstall"], "uninstall")?;
    says(&text, &["Uninstall ProtonnCord?", "plugins, themes and their data", "Cancel"], "uninstall")?;
    if places.installed().is_none() || !places.home.join("plugins").is_dir() {
        return Err("closing the uninstall question removed something".into());
    }
    println!("Over an install it offers to reinstall or uninstall, and closing either question changes nothing.");
    println!("Captures: {}", check.captures.display());
    Ok(())
}
