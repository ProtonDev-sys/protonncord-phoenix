//! `looks`: checks what a theme does to Phoenix besides a background, on a
//! separate Phoenix, from captures. Each theme is chosen live by its
//! `.active` file, as the Themes page saves it, and cleared again; each
//! check reads the flat pixels of the main window (surfaces, not text or
//! avatars). The account's gradient client theme is what Phoenix shows
//! without a theme, so every panel starts out in that gradient's colours.

use crate::{
    files::{self, Result},
    phoenix::Phoenix,
    screen::{self, Capture},
};
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HWND;

/// A theme to choose, and what its flat pixels must show.
struct Case {
    id: &'static str,
    manifest: &'static str,
    /// What is checked, said once it holds.
    what: &'static str,
    /// The share of flat pixels `test` must accept.
    least: f32,
    test: fn([u8; 3]) -> bool,
}

const CASES: &[Case] = &[
    Case {
        id: "green",
        manifest: r##"{ "name": "Green", "colors": {
  "background-base-lowest": "#003300", "background-base-lower": "#004400", "background-base-low": "#005500",
  "background-surface-high": "#006600", "background-surface-higher": "#007700", "background-surface-highest": "#008800",
  "text-default": "#ccffcc", "text-muted": "#88cc88" } }"##,
        what: "A theme's surface colours paint the panels, over the gradient client theme",
        least: 0.8,
        test: green,
    },
    Case {
        id: "panels",
        manifest: r##"{ "name": "Panels", "panels": "#b35900" }"##,
        what: "A theme's panels colour paints the gradient client theme's panels",
        least: 0.6,
        test: orange,
    },
    Case {
        id: "grey",
        manifest: r#"{ "name": "Grey", "saturation": 0 }"#,
        what: "A theme's saturation of 0 leaves the interface grey",
        least: 0.97,
        test: grey,
    },
    Case {
        id: "light",
        manifest: r#"{ "name": "Light", "base": "light" }"#,
        what: "A theme based on Phoenix's light theme is light, whatever the account uses",
        least: 0.7,
        test: light,
    },
];

/// Fonts every Windows has.
const FONTS: &str =
    r#"{ "name": "Fonts", "fonts": { "text": "Courier New", "code": "Times New Roman", "headings": "Courier New" } }"#;

pub fn run() -> Result {
    files::build()?;
    let home = files::test_home("looks")?;
    let themes = home.join("themes");
    for case in CASES {
        write(&themes, case.id, case.manifest)?;
    }
    write(&themes, "fonts", FONTS)?;
    let phoenix = Phoenix::launch(&home, &[])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    // Phoenix connects, and draws what it shows once it has.
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(15) {
        screen::hover(window, 40, 40);
        thread::sleep(Duration::from_millis(500));
    }
    let read = |name: &str| -> Result<Capture> {
        rest(window);
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        Ok(capture)
    };
    let plain = read("plain")?;
    let report = |capture: &Capture, test: fn([u8; 3]) -> bool| share(&plain, capture, test);
    for case in CASES {
        let before = report(&plain, case.test);
        if before >= case.least {
            return Err(format!("{}: Phoenix shows it without the theme ({:.0}%)", case.what, before * 100.0));
        }
        activate(&themes, Some(case.id))?;
        let seen = wait(&captures, case.id, &read, &|capture| report(capture, case.test) >= case.least)?;
        println!("{} ({:.0}% of the surfaces, {:.0}% without it).", case.what, report(&seen, case.test) * 100.0, before * 100.0);
        activate(&themes, None)?;
        let name = format!("{}-off", case.id);
        wait(&captures, &name, &read, &|capture| changed(&plain, capture) <= 0.01)?;
    }
    println!("Clearing each theme gave Phoenix's own look back, live.");
    // Fonts change the text, not the surfaces: much of the window's text
    // moves, and clearing the theme puts every glyph back. How much of the
    // window that is depends on its size and on how many friends are online:
    // more than the 1% another frame of the same look may differ by.
    activate(&themes, Some("fonts"))?;
    let seen = wait(&captures, "fonts", &read, &|capture| changed(&plain, capture) > 0.01)?;
    println!("A theme's fonts redraw Phoenix's text in them ({:.1}% of the window changed).", changed(&plain, &seen) * 100.0);
    activate(&themes, None)?;
    wait(&captures, "fonts-off", &read, &|capture| changed(&plain, capture) <= 0.01)?;
    // The two themes that change the most, one after the other.
    activate(&themes, Some("green"))?;
    wait(&captures, "switch-green", &read, &|capture| report(capture, green) >= 0.8)?;
    activate(&themes, Some("light"))?;
    wait(&captures, "switch-light", &read, &|capture| report(capture, light) >= 0.7 && report(capture, green) < 0.05)?;
    activate(&themes, None)?;
    wait(&captures, "switch-off", &read, &|capture| changed(&plain, capture) <= 0.01)?;
    println!("Switching from one theme to another and back to none left nothing of either.");
    drop(phoenix);
    Ok(())
}

/// Reads the window until `test` accepts what it shows, for 30 seconds.
fn wait(captures: &Path, name: &str, read: &dyn Fn(&str) -> Result<Capture>, test: &dyn Fn(&Capture) -> bool) -> Result<Capture> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let capture = read(name)?;
        if test(&capture) {
            return Ok(capture);
        }
        if Instant::now() > deadline {
            return Err(format!(
                "timed out waiting for {name}. Captures: {} and {}",
                captures.join("plain.bmp").display(),
                captures.join(format!("{name}.bmp")).display()
            ));
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn rest(window: HWND) {
    screen::hover(window, 40, 40);
    thread::sleep(Duration::from_millis(700));
}

fn write(themes: &Path, id: &str, manifest: &str) -> Result {
    let folder = themes.join(id);
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    fs::write(folder.join("theme.json"), manifest).map_err(|error| error.to_string())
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

/// Of the pixels that are flat in `plain` (a surface without the theme,
/// not text, an avatar or an edge), the share `test` accepts in `capture`.
/// A vivid one is a notice or a button, drawn in a colour of its own: the
/// purple notice that Streamer Mode is on is there whenever OBS runs.
fn share(plain: &Capture, capture: &Capture, test: fn([u8; 3]) -> bool) -> f32 {
    if (plain.width, plain.height) != (capture.width, capture.height) {
        return 0.0;
    }
    let near = |a: [u8; 3], b: [u8; 3]| (0..3).all(|channel| a[channel].abs_diff(b[channel]) <= 2);
    let (mut flat, mut hits) = (0usize, 0usize);
    for y in 0..plain.height - 1 {
        for x in 0..plain.width - 1 {
            let own = plain.pixel(x, y);
            // Black is the window's frame, which is not Phoenix's to paint.
            if own == [0; 3] || vivid(own) || !near(own, plain.pixel(x + 1, y)) || !near(own, plain.pixel(x, y + 1)) {
                continue;
            }
            flat += 1;
            hits += usize::from(test(capture.pixel(x, y)));
        }
    }
    hits as f32 / flat.max(1) as f32
}

fn vivid([red, green, blue]: [u8; 3]) -> bool {
    red.max(green).max(blue) - red.min(green).min(blue) >= 0x60
}

/// The share of pixels that differ visibly between two captures.
fn changed(a: &Capture, b: &Capture) -> f32 {
    if (a.width, a.height) != (b.width, b.height) {
        return 1.0;
    }
    let mut hits = 0usize;
    for y in 0..a.height {
        for x in 0..a.width {
            let (one, other) = (a.pixel(x, y), b.pixel(x, y));
            hits += usize::from((0..3).any(|channel| one[channel].abs_diff(other[channel]) > 12));
        }
    }
    hits as f32 / (a.width * a.height).max(1) as f32
}

/// One of the green theme's surfaces, or a step lighter for a hover.
fn green([red, green, blue]: [u8; 3]) -> bool {
    green >= 0x28 && red < 0x20 && blue < 0x20
}

/// The panels colour, `#b35900`.
fn orange([red, green, blue]: [u8; 3]) -> bool {
    red.abs_diff(0xb3) <= 8 && green.abs_diff(0x59) <= 8 && blue <= 8
}

/// No hue to speak of.
fn grey([red, green, blue]: [u8; 3]) -> bool {
    red.max(green).max(blue) - red.min(green).min(blue) <= 6
}

/// A light surface.
fn light([red, green, blue]: [u8; 3]) -> bool {
    red.min(green).min(blue) >= 0xc8
}
