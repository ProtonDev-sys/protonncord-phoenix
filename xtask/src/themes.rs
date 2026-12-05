//! `themes`: captures every kind of surface Phoenix draws under each bundled
//! theme, for looking at: the home view with its title bar, server list,
//! unread pills and account panel, a tooltip, a scrollbar, a dialog, the
//! account's pop-out, the @Protonn DM with a message menu, the reply bar,
//! a selection and focus rings, and User Settings with the Themes page.
//! Nothing is sent and no setting changes; each step that cannot find what
//! it looks for says so and goes on. The captures are under
//! `target\protoncord-test\themes\captures`.

use crate::{
    e2e::Ui,
    files::{self, Result},
    phoenix::Phoenix,
    screen::{self, Capture, Line},
};
use std::{fs, path::Path, thread, time::Duration};
use windows::Win32::Foundation::HWND;

/// The bundled themes, and Discord's own look first.
const THEMES: [Option<&str>; 4] = [None, Some("aurora"), Some("midnight-orchid"), Some("christmas-cat")];

/// Tours the themes named, or Discord's own look and every bundled theme.
pub fn run(only: &[&str]) -> Result {
    files::build()?;
    let home = files::test_home("themes")?;
    let themes = home.join("themes");
    for name in THEMES.into_iter().flatten() {
        let installed = themes.join(name);
        fs::create_dir_all(&installed).map_err(|error| error.to_string())?;
        for file in crate::install::theme_files(&files::root().join("themes").join(name))? {
            fs::copy(&file, installed.join(file.file_name().expect("a file"))).map_err(|error| error.to_string())?;
        }
    }
    let phoenix = Phoenix::launch(&home, &[])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    // Phoenix replaces its startup window with the main one, then connects.
    thread::sleep(Duration::from_secs(20));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let ui = Ui { window, captures: captures.clone(), phoenix: &phoenix };
    for theme in THEMES {
        let name = theme.unwrap_or("discord");
        if !only.is_empty() && !only.contains(&name) {
            continue;
        }
        activate(&themes, theme)?;
        thread::sleep(Duration::from_secs(3));
        tour(&ui, name);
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
    Ok(())
}

/// Goes round Phoenix's surfaces, saving a capture of each as
/// `<theme>-<surface>.bmp`.
fn tour(ui: &Ui, theme: &str) {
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
    // account panel.
    screen::click(window, 44, 60);
    thread::sleep(Duration::from_secs(2));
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
    // The account's pop-out, from its avatar in the account panel.
    screen::click(window, 44, home.height - 45);
    thread::sleep(Duration::from_millis(1500));
    shot("account-popout");
    screen::press_escape(window);
    thread::sleep(Duration::from_millis(800));
    // The @Protonn DM.
    let Some(row) = lines.iter().find(|line| line.text == crate::live::CONVERSATION && line.x < home.width / 3) else {
        skip("dm", "no Protonn row in the DM list");
        return settings(ui, theme);
    };
    let (x, y) = row.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(4));
    screen::hover(window, home.width - 60, 120);
    thread::sleep(Duration::from_millis(700));
    let Some((dm, lines)) = shot("dm") else { return };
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
    settings(ui, theme);
}

/// User Settings, and ProtonnCord's Themes page in it.
fn settings(ui: &Ui, theme: &str) {
    let window = ui.window;
    let steps = || -> Result {
        ui.open_settings()?;
        ui.wait_for(|text| text == "ProtonnCord", "the ProtonnCord heading", &format!("{theme}-settings"))?;
        ui.open("Themes")?;
        ui.wait_for(|text| text == "Christmas Cat", "the Themes page", &format!("{theme}-themes-page"))?;
        thread::sleep(Duration::from_millis(800));
        ui.read(&format!("{theme}-themes-page"))?;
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
