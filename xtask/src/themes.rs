//! `themes`: captures every kind of surface Phoenix draws under each bundled
//! theme, for looking at: the Friends page with its title bar, server list,
//! unread pills, buttons and account panel, a tooltip, a scrollbar, a
//! dialog, the account's pop-out, the @Protonn DM with a message menu and
//! a row of it under the pointer, the reply bar, a selection and focus
//! rings, the voice panel of a call that never leaves Phoenix, a server
//! with its member list, and User Settings with the Themes and Plugins
//! pages. Nothing is sent and no setting changes; each step that cannot
//! find what it looks for says so and goes on. The captures are under
//! `target\protoncord-test\themes\captures`.
//!
//! `themes plain` does the same with Phoenix drawing its standard theme,
//! whatever client theme the account has, and keeps its captures under
//! `target\protoncord-test\themes-plain\captures`. Phoenix keeps the
//! settings it decoded, so that run has a copy of the test Phoenix's data
//! to itself, made anew each time.

use crate::{
    e2e::Ui,
    files::{self, Result},
    phoenix::{self, Phoenix},
    screen::{self, Capture, Line},
};
use std::{fs, path::Path, thread, time::Duration};
use windows::Win32::Foundation::HWND;

/// How many times Phoenix's connection to Discord dropped over the calls
/// the tour started: none, or what holds a call back is not what Discord
/// takes without a word.
static DROPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The bundled themes, and Discord's own look first.
const THEMES: [Option<&str>; 4] = [None, Some("aurora"), Some("midnight-orchid"), Some("christmas-cat")];

/// Tours the themes named, or Discord's own look and every bundled theme;
/// or with `keys`, checks the keys that change shapes and text.
pub fn run(only: &[&str]) -> Result {
    files::build()?;
    // `plain`: Phoenix draws its standard theme, whatever client theme
    // the account has. `voice`: only the voice panel's captures.
    let plain = only.contains(&"plain");
    let voice_only = only.contains(&"voice");
    let only: Vec<&str> = only.iter().copied().filter(|name| !matches!(*name, "plain" | "voice")).collect();
    let home = files::test_home(if plain { "themes-plain" } else { "themes" })?;
    let themes = home.join("themes");
    for name in THEMES.into_iter().flatten() {
        let installed = themes.join(name);
        fs::create_dir_all(&installed).map_err(|error| error.to_string())?;
        for file in crate::install::theme_files(&files::root().join("themes").join(name))? {
            fs::copy(&file, installed.join(file.file_name().expect("a file"))).map_err(|error| error.to_string())?;
        }
    }
    // A call started here never leaves Phoenix (native/host/src/test_account.rs).
    let data = if plain { plain_data()?.to_string_lossy().into_owned() } else { String::new() };
    let mut environment = vec![("PROTONCORD_TEST_NO_VOICE", "1")];
    if plain {
        environment.push(("PROTONCORD_TEST_PLAIN_THEME", "1"));
        environment.push((phoenix::DATA_DIR, &data));
    }
    // Phoenix's own log, where it says when its gateway connection drops.
    let own_log = (if plain { std::path::PathBuf::from(&data) } else { phoenix::test_data()? }).join("logs").join("discord-desktop.log");
    let phoenix = Phoenix::launch(&home, &environment)?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    // Phoenix replaces its startup window with the main one, then connects.
    thread::sleep(Duration::from_secs(20));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    if plain {
        phoenix
            .wait_for_log("the account's client theme was not read", 1, Duration::from_secs(60))
            .map_err(|_| "Phoenix read the account's settings without the host skipping its client theme".to_owned())?;
    }
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let ui = Ui { window, captures: captures.clone(), phoenix: &phoenix };
    if only == ["keys"] {
        let result = keys(&ui, &themes);
        println!("Captures: {}", captures.display());
        return result;
    }
    for theme in THEMES {
        let name = theme.unwrap_or("discord");
        if !only.is_empty() && !only.contains(&name) {
            continue;
        }
        activate(&themes, theme)?;
        thread::sleep(Duration::from_secs(3));
        if theme.is_none() {
            // A client theme's ground changes down the window; a standard
            // theme's is one colour.
            let (shown, _) = ui.read("discord-ground")?;
            let column = shown.width * 3 / 5;
            let (top, foot) = (ground(&shown, column, 140..shown.height / 3), ground(&shown, column, shown.height * 2 / 3..shown.height - 140));
            println!("The ground under Discord's own look is {top:?} at the top of the window and {foot:?} at its foot.");
            let apart: i32 = top.iter().zip(foot).map(|(&a, b)| (i32::from(a) - i32::from(b)).abs()).sum();
            // The account's gradient is as little as nine apart there.
            if plain && apart > 2 {
                return Err("Phoenix still draws the account's client theme; see discord-ground.bmp".into());
            }
        }
        tour(&ui, name, voice_only, &own_log);
        if let Some(id) = theme {
            match flicker(&ui, &themes.join(id), name) {
                Ok(report) => println!("{name}: editing theme.json: {report}"),
                Err(error) => println!("{name}: editing theme.json: {error}"),
            }
        }
        println!("{name}: captured.");
    }
    activate(&themes, None)?;
    println!("Captures: {}", captures.display());
    match DROPPED.load(std::sync::atomic::Ordering::Relaxed) {
        0 => Ok(()),
        times => Err(format!("Phoenix's connection to Discord dropped {times} times while a call was held back")),
    }
}

/// Goes round Phoenix's surfaces, saving a capture of each as
/// `<theme>-<surface>.bmp`.
fn tour(ui: &Ui, theme: &str, voice_only: bool, own_log: &Path) {
    let window = ui.window;
    let shot = |surface: &str| -> Option<(Capture, Vec<Line>)> {
        let name = format!("{theme}-{surface}");
        match ui.read(&name) {
            Ok(read) => Some(read),
            Err(error) => {
                println!("{name}: {error}");
                None
            }
        }
    };
    let skip = |surface: &str, why: &str| println!("{theme}-{surface}: not captured, {why}");
    // Home: the Friends page, the DM list, the server list's pills and the
    // account panel. The home button opens the conversation last shown, so
    // the Friends row is pressed as well.
    screen::click(window, 44, 60);
    thread::sleep(Duration::from_secs(2));
    if let Ok((_, lines)) = ui.read(&format!("{theme}-home")) {
        if let Some(friends) = lines.iter().find(|line| line.text.starts_with("Friends") && line.x < 360) {
            let (x, y) = friends.center();
            screen::click(window, x, y);
            thread::sleep(Duration::from_secs(2));
        }
    }
    screen::hover(window, 700, 1400);
    thread::sleep(Duration::from_millis(700));
    let Some((home, lines)) = shot("home") else { return };
    // A tooltip: the server list's second icon.
    screen::hover(window, 44, 116);
    thread::sleep(Duration::from_millis(1200));
    shot("tooltip");
    // A scrollbar shows while the DM list scrolls.
    screen::hover(window, 230, home.height / 2);
    screen::scroll(window, 230, home.height / 2, -2);
    thread::sleep(Duration::from_millis(400));
    shot("scrollbar");
    screen::scroll(window, 230, home.height / 2, 2);
    thread::sleep(Duration::from_millis(400));
    // A dialog: the quick switcher.
    match lines.iter().find(|line| line.text.starts_with("Find or start")) {
        Some(line) => {
            let (x, y) = line.center();
            screen::click(window, x, y);
            thread::sleep(Duration::from_millis(1500));
            shot("dialog");
            screen::press_escape(window);
            thread::sleep(Duration::from_millis(800));
        }
        None => skip("dialog", "no Find or start a conversation button"),
    }
    // The account's pop-out, from its avatar in the account panel. It is
    // gone before anything else is pressed: a press meant for the DM list
    // would land in it.
    screen::click(window, 44, home.height - 45);
    thread::sleep(Duration::from_millis(1500));
    shot("account-popout");
    screen::press_escape(window);
    thread::sleep(Duration::from_millis(1500));
    // The @Protonn DM.
    let Some(row) = lines.iter().find(|line| crate::live::names_the_conversation(&line.text) && line.x < home.width / 3) else {
        skip("dm", "no Protonn row in the DM list");
        return settings(ui, theme);
    };
    let (x, y) = row.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(4));
    screen::hover(window, home.width - 60, 120);
    thread::sleep(Duration::from_millis(700));
    let Some((dm, lines)) = shot("dm") else { return };
    voice(ui, theme, &dm, &lines, own_log);
    if voice_only {
        return;
    }
    // A message near the foot of the conversation, above the message box.
    let message = lines
        .iter()
        .filter(|line| line.x > dm.width / 3 + 60 && line.y > 200 && line.y < dm.height - 160 && line.text.len() > 12)
        .max_by_key(|line| line.y)
        .cloned();
    match message {
        Some(message) => {
            let (x, y) = message.center();
            screen::hover(window, x, y);
            thread::sleep(Duration::from_millis(900));
            shot("message-hover");
            screen::right_click(window, x, y);
            thread::sleep(Duration::from_millis(1500));
            match shot("message-menu") {
                Some((_, menu)) => match menu.iter().find(|line| line.text == "Reply") {
                    Some(reply) => {
                        // A row of the menu under the pointer.
                        if let Some(row) = menu.iter().find(|line| line.text == "Copy Text") {
                            let (hx, hy) = row.center();
                            screen::hover(window, hx, hy);
                            thread::sleep(Duration::from_millis(700));
                            shot("menu-hover");
                        }
                        let (rx, ry) = reply.center();
                        screen::click(window, rx, ry);
                        thread::sleep(Duration::from_millis(1500));
                        shot("reply-bar");
                        screen::press_escape(window);
                        thread::sleep(Duration::from_millis(800));
                    }
                    None => {
                        skip("reply-bar", "the message menu has no Reply");
                        screen::press_escape(window);
                    }
                },
                None => screen::press_escape(window),
            }
            // A selection: dragged across the message's text.
            drag(window, (message.x + 2, message.center().1), (message.right - 2, message.center().1));
            thread::sleep(Duration::from_millis(900));
            shot("selection");
            screen::click(window, dm.width - 40, dm.height / 2);
            thread::sleep(Duration::from_millis(500));
        }
        None => skip("message-menu", "no message in the DM"),
    }
    // Focus rings follow the Tab key.
    for _ in 0..3 {
        screen::press_key(window, 0x09, 0x0F);
        thread::sleep(Duration::from_millis(300));
    }
    thread::sleep(Duration::from_millis(600));
    shot("focus");
    screen::press_escape(window);
    thread::sleep(Duration::from_millis(500));
    // A server: its channel list, a channel and the member list. Only the
    // test server is opened, through the quick switcher.
    match shot("before-server") {
        Some((shown, _)) => match crate::catalogue::switch_to_the_test_server(window, &shown, &ui.captures, &format!("{theme}-switch")) {
            Ok((x, y)) => {
                screen::hover(window, shown.width / 2, shown.height / 2);
                thread::sleep(Duration::from_millis(900));
                let server = shot("server");
                // A channel's row under the pointer, below the server's name.
                screen::hover(window, x, y + 120);
                thread::sleep(Duration::from_millis(900));
                shot("server-hover");
                if let Some((server, lines)) = server {
                    members(ui, theme, &server, &lines);
                }
            }
            Err(error) => skip("server", &error),
        },
        None => skip("server", "the window could not be read"),
    }
    settings(ui, theme);
}

/// The commonest colour down the column `x` of a capture, over `rows`:
/// what is behind whatever is written there.
fn ground(capture: &Capture, x: i32, rows: std::ops::Range<i32>) -> [u8; 3] {
    let mut seen: std::collections::HashMap<[u8; 3], usize> = std::collections::HashMap::new();
    for y in rows {
        *seen.entry(capture.pixel(x, y)).or_default() += 1;
    }
    seen.into_iter().max_by_key(|&(_, count)| count).map(|(colour, _)| colour).unwrap_or_default()
}

/// A copy of the test Phoenix's data for one run under the standard theme.
/// Phoenix keeps the settings it decoded and does not ask Discord for them
/// again, so a run that skips the client theme leaves its data without one:
/// that must not be the data every other test starts from. The host skips
/// the client theme only in a folder marked as this one is.
fn plain_data() -> Result<std::path::PathBuf> {
    let data = phoenix::test_data()?;
    let copy = files::root().join("target").join("protoncord-test").join("phoenix-data-plain");
    if copy.exists() {
        fs::remove_dir_all(&copy).map_err(|error| format!("cannot clear {}: {error}", copy.display()))?;
    }
    files::copy_tree(&data, &copy).map_err(|error| format!("cannot copy {} to {}: {error}", data.display(), copy.display()))?;
    fs::write(copy.join("throwaway"), "A copy for one test; see xtask/src/themes.rs.\n").map_err(|error| error.to_string())?;
    Ok(copy)
}

/// The voice panel, with the conversation `dm` open: a call started from
/// its header, a button of the panel under the pointer, and the call hung
/// up again. The host holds every voice command back, so Discord never
/// hears of the call and nobody is rung; without that, nothing is pressed.
/// Phoenix's connection to Discord must stay as it is through all of it:
/// `own_log` is where Phoenix says when it does not.
fn voice(ui: &Ui, theme: &str, dm: &Capture, lines: &[Line], own_log: &Path) {
    let window = ui.window;
    let name = format!("{theme}-voice");
    let held = || ui.phoenix.log().matches("held back a voice state update").count();
    let reconnects = || fs::read(own_log).map(|log| String::from_utf8_lossy(&log).matches("Reconnecting {").count()).unwrap_or(0);
    let dropped = reconnects();
    if !ui.phoenix.log().contains("voice state updates are held back") {
        return println!("{name}: not captured, voice commands do not pass the host: a call would be a real one");
    }
    let Some(search) = lines.iter().find(|line| line.y < 110 && line.x > dm.width / 2 && line.text.starts_with("Search")) else {
        return println!("{name}: not captured, no search box in the conversation's header");
    };
    // The panel's title, over the account panel.
    let titled = |lines: &[Line], shown: &Capture| -> Option<Line> {
        lines.iter().find(|line| line.x < 400 && line.y > shown.height / 2 && line.text.starts_with("Waiting for Voice")).cloned()
    };
    // The call button is the first of five left of the search.
    let (x, y) = (search.x - 198, search.center().1);
    let before = held();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(3));
    screen::hover(window, dm.width / 2, dm.height / 2);
    thread::sleep(Duration::from_secs(1));
    let Ok((shown, read)) = ui.read(&name) else { return };
    let Some(title) = titled(&read, &shown) else {
        return println!("{name}: the call button showed no voice panel");
    };
    let (left, middle) = (title.x, title.center().1);
    // The first of the panel's four buttons, under its title.
    screen::hover(window, left + 38, middle + 53);
    thread::sleep(Duration::from_millis(900));
    let _ = ui.read(&format!("{name}-hover"));
    // Hanging up is the last thing in the title's row.
    screen::click(window, left + 318, middle + 9);
    thread::sleep(Duration::from_secs(2));
    screen::hover(window, dm.width - 60, 120);
    thread::sleep(Duration::from_millis(700));
    let gone = ui.read(&format!("{name}-left")).is_ok_and(|(shown, read)| titled(&read, &shown).is_none());
    println!(
        "{name}: the voice panel was shown{}; {} voice state updates held back",
        if gone { " and went when the call was hung up" } else { ", and is still shown after hanging up" },
        held() - before
    );
    let times = reconnects().saturating_sub(dropped);
    if times > 0 {
        println!("{name}: Phoenix's connection to Discord dropped {times} times over the call");
        DROPPED.fetch_add(times, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The member list of the server shown, in `server` with its `lines`. The
/// button left of the channel's search shows and hides it: it is shown for
/// its captures, and left as it was found.
fn members(ui: &Ui, theme: &str, server: &Capture, lines: &[Line]) {
    let window = ui.window;
    let name = format!("{theme}-server-members");
    let Some(search) = lines.iter().find(|line| line.y < 110 && line.x > server.width / 2 && line.text.starts_with("Search")) else {
        return println!("{name}: not captured, no search box in the channel's header");
    };
    let (x, y) = (search.x - 38, search.center().1);
    // Nothing else is written down the window's right edge.
    let listed = |capture: &Capture, lines: &[Line]| -> Vec<Line> {
        lines.iter().filter(|line| line.x > capture.width - 300 && line.y > 110 && line.y < capture.height - 110).cloned().collect()
    };
    let press = || {
        screen::click(window, x, y);
        thread::sleep(Duration::from_millis(1500));
        // Away from the button, whose tooltip goes.
        screen::hover(window, server.width / 2, server.height / 2);
        thread::sleep(Duration::from_millis(800));
    };
    let was = listed(server, lines).len();
    press();
    let Ok((mut capture, mut read)) = ui.read(&name) else { return };
    if listed(&capture, &read).len() < was {
        // It was shown, and the press hid it.
        press();
        match ui.read(&name) {
            Ok(again) => (capture, read) = again,
            Err(_) => return,
        }
    }
    let rows = listed(&capture, &read);
    if rows.is_empty() {
        // Whatever the press opened instead goes.
        screen::press_escape(window);
        return println!("{name}: the button left of the channel's search shows no member list");
    }
    // A member under the pointer: under the list's first heading.
    if let Some(member) = rows.get(1) {
        let (mx, my) = member.center();
        screen::hover(window, mx, my);
        thread::sleep(Duration::from_millis(900));
        let _ = ui.read(&format!("{theme}-server-member-hover"));
    }
    if was == 0 {
        press();
    }
}

/// User Settings, and ProtonnCord's Themes and Plugins pages in it.
fn settings(ui: &Ui, theme: &str) {
    let window = ui.window;
    let steps = || -> Result {
        ui.open_settings()?;
        ui.group_in_view(&format!("{theme}-settings"))?;
        ui.open("Themes")?;
        ui.wait_for(|text| text == "Christmas Cat", "the Themes page", &format!("{theme}-themes-page"))?;
        thread::sleep(Duration::from_millis(800));
        ui.read(&format!("{theme}-themes-page"))?;
        ui.open("Plugins")?;
        thread::sleep(Duration::from_millis(1500));
        ui.read(&format!("{theme}-plugins-page"))?;
        Ok(())
    };
    if let Err(error) = steps() {
        println!("{theme}-settings: {error}");
    }
    screen::press_escape(window);
    thread::sleep(Duration::from_millis(1200));
}

/// Edits the active theme's `theme.json` (one colour a step off, then
/// back) while capturing the window as fast as it can, and reports the
/// most of the window any frame showed that was in neither the frame
/// before the edit nor the one after it settled: a frame drawn in Discord's
/// own colours, or with the background missing, between the two. What
/// changes for good, such as a message arriving, is not counted. Saves the
/// worst frame, at a quarter of its size, as `<theme>-flicker.bmp`.
fn flicker(ui: &Ui, folder: &Path, theme: &str) -> Result<String> {
    /// How far a pixel may move, summed over its channels, and still be
    /// the same: the edited colour is a step off, and GIFs are not used.
    const SAME: i32 = 24;
    /// Every how many pixels, across and down, frames are compared.
    const STEP: usize = 4;
    let window = ui.window;
    let path = folder.join("theme.json");
    let original = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    // The last colour in the file, its last digit one off.
    let at = original.rfind("\"#").ok_or("theme.json has no colour to edit")? + 7;
    let digit = original.as_bytes().get(at).filter(|digit| digit.is_ascii_hexdigit()).ok_or("theme.json has no colour to edit")?;
    let mut edited = original.clone();
    edited.replace_range(at..=at, if *digit == b'0' { "1" } else { "0" });
    // Frames as every STEP-th pixel's colour.
    let sample = |frame: &Capture| -> Vec<[u8; 3]> {
        (0..frame.height as usize)
            .step_by(STEP)
            .flat_map(|y| (0..frame.width as usize).step_by(STEP).map(move |x| (x, y)))
            .map(|(x, y)| frame.pixel(x as i32, y as i32))
            .collect()
    };
    let differs = |a: &[[u8; 3]], b: &[[u8; 3]]| -> Vec<bool> {
        if a.len() != b.len() {
            return vec![true; a.len()];
        }
        a.iter()
            .zip(b)
            .map(|(a, b)| (0..3).map(|at| (i32::from(a[at]) - i32::from(b[at])).abs()).sum::<i32>() > SAME)
            .collect()
    };
    let mut report = Vec::new();
    let mut worst: Option<(f32, Capture)> = None;
    for text in [&edited, &original] {
        let before = sample(&screen::capture(window)?);
        fs::write(&path, text).map_err(|error| error.to_string())?;
        let start = std::time::Instant::now();
        let mut frames = Vec::new();
        while start.elapsed() < Duration::from_millis(2500) {
            let frame = screen::capture(window)?;
            frames.push((sample(&frame), (frame.width as usize).div_ceil(STEP), (frame.height as usize).div_ceil(STEP)));
        }
        thread::sleep(Duration::from_millis(500));
        let after = sample(&screen::capture(window)?);
        let count = frames.len();
        for (sampled, width, height) in frames {
            let share = differs(&sampled, &before)
                .into_iter()
                .zip(differs(&sampled, &after))
                .filter(|&(from_before, from_after)| from_before && from_after)
                .count() as f32
                / sampled.len().max(1) as f32;
            if worst.as_ref().is_none_or(|(most, _)| share > *most) {
                let pixels = sampled.iter().flat_map(|&[red, green, blue]| [blue, green, red, 255]).collect();
                worst = Some((share, Capture { width: width as i32, height: height as i32, pixels }));
            }
        }
        report.push(count);
    }
    fs::write(&path, &original).map_err(|error| error.to_string())?;
    let (share, frame) = worst.ok_or("no frames")?;
    frame.save(&ui.captures.join(format!("{theme}-flicker.bmp")));
    Ok(format!(
        "{} and {} frames; at most {:.2}% of the window was in neither the frame before nor after",
        report[0],
        report[1],
        share * 100.0
    ))
}

// Posts a left-button drag from one point of a capture to another; the
/// real cursor never moves.
fn drag(window: HWND, from: (i32, i32), to: (i32, i32)) {
    screen::press_and_move(window, from, to);
}

/// `themes keys`: shows that `radius`, `shadows` and `text-size` each change
/// what Phoenix draws, live, and that an out-of-range value is reported on
/// the theme's card. Midnight Orchid's `theme.json` is rewritten with each
/// key in turn, and the home view and
/// the account's pop-out are captured as `keys-<variant>-home.bmp` and
/// `keys-<variant>-popout.bmp`.
fn keys(ui: &Ui, themes: &Path) -> Result {
    let window = ui.window;
    let path = themes.join("midnight-orchid").join("theme.json");
    let original = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let value: serde_json::Value = serde_json::from_str(&original).map_err(|error| error.to_string())?;
    let with = |keys: &[(&str, serde_json::Value)]| -> Result<String> {
        let mut value = value.clone();
        let object = value.as_object_mut().ok_or("theme.json is not an object")?;
        for key in ["radius", "shadows", "text-size"] {
            object.remove(key);
        }
        for (key, setting) in keys {
            object.insert((*key).to_owned(), setting.clone());
        }
        serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
    };
    activate(themes, Some("midnight-orchid"))?;
    let variants: [(&str, Vec<(&str, serde_json::Value)>); 7] = [
        ("plain", vec![]),
        ("square", vec![("radius", serde_json::json!(0))]),
        ("round", vec![("radius", serde_json::json!(3))]),
        ("no-shadows", vec![("shadows", serde_json::json!("none"))]),
        ("red-shadows", vec![("shadows", serde_json::json!("#ff0000"))]),
        ("big-text", vec![("text-size", serde_json::json!(1.4))]),
        ("small-text", vec![("text-size", serde_json::json!(0.8))]),
    ];
    let mut plain: Option<(Capture, Capture)> = None;
    let mut failures = Vec::new();
    for (name, settings) in &variants {
        fs::write(&path, with(settings)?).map_err(|error| error.to_string())?;
        thread::sleep(Duration::from_secs(3));
        screen::click(window, 44, 60);
        thread::sleep(Duration::from_millis(1500));
        screen::hover(window, 700, 1400);
        thread::sleep(Duration::from_millis(500));
        let (home, lines) = ui.read(&format!("keys-{name}-home"))?;
        let search = lines.iter().find(|line| line.text.starts_with("Find or start")).map(|line| line.right - line.x);
        screen::click(window, 44, home.height - 45);
        thread::sleep(Duration::from_millis(1500));
        let (popout, popout_lines) = ui.read(&format!("keys-{name}-popout"))?;
        // Text is drawn in records of a shadow's size: it must stay. (At
        // 0.8 it is too small for Windows to read.)
        if *name != "small-text" && !popout_lines.iter().any(|line| line.text.contains("Edit Profile")) {
            failures.push(format!("{name}: the pop-out has no readable Edit Profile"));
        }
        screen::press_escape(window);
        thread::sleep(Duration::from_millis(800));
        let Some((plain_home, plain_popout)) = &plain else {
            println!("keys: plain: the search box's text is {search:?} pixels wide");
            plain = Some((home, popout));
            continue;
        };
        let changed = |a: &Capture, b: &Capture| -> usize {
            if a.width != b.width || a.height != b.height {
                return usize::MAX;
            }
            a.pixels
                .chunks_exact(4)
                .zip(b.pixels.chunks_exact(4))
                .filter(|(a, b)| (0..3).map(|at| i32::from(a[at]).abs_diff(i32::from(b[at]))).sum::<u32>() > 24)
                .count()
        };
        let red = |capture: &Capture| -> usize {
            capture
                .pixels
                .chunks_exact(4)
                .filter(|pixel| i32::from(pixel[2]) > i32::from(pixel[1]) + 40 && i32::from(pixel[2]) > i32::from(pixel[0]) + 40)
                .count()
        };
        let (home_changed, popout_changed) = (changed(&home, plain_home), changed(&popout, plain_popout));
        let report = match *name {
            "red-shadows" => format!(
                "{popout_changed} pixels of the pop-out changed; red pixels {} -> {}",
                red(plain_popout),
                red(&popout)
            ),
            "big-text" | "small-text" => format!("the search box's text is {search:?} pixels wide; {home_changed} pixels of home changed"),
            _ => format!("{home_changed} pixels of home and {popout_changed} of the pop-out changed"),
        };
        println!("keys: {name}: {report}");
        if home_changed == 0 && popout_changed == 0 {
            failures.push(format!("{name} changed nothing"));
        }
    }
    // An out-of-range value: the theme's card says why.
    fs::write(&path, with(&[("text-size", serde_json::json!(5))])?).map_err(|error| error.to_string())?;
    let card = (|| -> Result {
        ui.open_settings()?;
        ui.group_in_view("keys-invalid")?;
        ui.open("Themes")?;
        ui.wait_for(|text| text.contains("text-size must be"), "text-size's error on the card", "keys-invalid")?;
        Ok(())
    })();
    screen::press_escape(window);
    thread::sleep(Duration::from_millis(1200));
    fs::write(&path, &original).map_err(|error| error.to_string())?;
    match card {
        Ok(()) => println!("keys: text-size 5: the card says \"text-size must be from 0.5 to 2\""),
        Err(error) => failures.push(format!("text-size 5: {error}")),
    }
    activate(themes, None)?;
    if failures.is_empty() { Ok(()) } else { Err(failures.join("\n")) }
}

fn activate(themes: &Path, id: Option<&str>) -> Result {
    let active = themes.join(".active");
    match id {
        Some(id) => fs::write(&active, id).map_err(|error| error.to_string()),
        None => match fs::remove_file(&active) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        },
    }
}
