//! `theme-editor`: makes, changes, copies, removes and brings in themes
//! with the Themes page's own buttons and the editor's own controls, in a
//! test Phoenix, and checks each against the theme's `theme.json` and the
//! window: a name and a colour typed, a colour's sliders clicked and
//! dragged, a colour found by the search and reset, a number's slider, a
//! font from a dropdown, an image chosen in Windows' dialog. The captures
//! are under `target\protoncord-test\theme-editor\captures`.
//!
//! The theme removed goes where the page sends it, the Recycle Bin.

use crate::{
    e2e::{Ui, loose},
    files::{self, Result},
    phoenix::Phoenix,
    screen::{self, Capture, Line},
};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// Waits until `found` gives something.
fn until<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = found() {
            return Ok(found);
        }
        if Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        thread::sleep(Duration::from_millis(300));
    }
}

/// The `theme.json` of the theme `id`, once it can be read.
fn manifest(themes: &Path, id: &str) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(themes.join(id).join("theme.json")).ok()?).ok()
}

/// The colour `#rrggbb` at `pointer` of a `theme.json`.
fn colour(manifest: &Value, pointer: &str) -> Option<[u8; 3]> {
    let hex = manifest.pointer(pointer)?.as_str()?.strip_prefix('#')?;
    let channel = |at: usize| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// A colour's hue in degrees, and its saturation and lightness, 0 to 1.
fn hsl([red, green, blue]: [u8; 3]) -> [f32; 3] {
    let [r, g, b] = [red, green, blue].map(|channel| f32::from(channel) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (delta, lightness) = (max - min, (max + min) / 2.0);
    if delta == 0.0 {
        return [0.0, 0.0, lightness];
    }
    let sector = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    [sector * 60.0, delta / (1.0 - (2.0 * lightness - 1.0).abs()), lightness]
}

/// Where a slider's line is in a capture: its left end, its width and
/// the row it is on.
#[derive(Clone, Copy)]
struct Track {
    left: i32,
    width: i32,
    y: i32,
}

impl Track {
    /// The middle of the line, where a press sets it half way.
    fn middle(&self) -> (i32, i32) {
        (self.left + self.width / 2, self.y)
    }
}

/// Discord's slider before what it is at, `value` as it was read: going
/// left from the end of those words, the first long run of pixels that are
/// not the card's own. The words may be read with the slider's knob as a
/// letter before them, so where they start says nothing.
fn slider_before(capture: &Capture, value: &Line, scale: f32) -> Option<Track> {
    track_before(capture, value.right, value.center().1, scale)
}

/// How far right of where a row's title starts its slider and what that is
/// at have both ended, with the card still under the point.
const PAST_SLIDER: f32 = 640.0;

/// Discord's slider on the row with this title, found without reading what
/// it is at: two characters by themselves are not always read. The line is
/// looked for level with the title and a little under it, where a row with
/// a line of help has it.
fn slider_beside(capture: &Capture, title: &Line, scale: f32) -> Option<Track> {
    let right = (title.x + (PAST_SLIDER * scale) as i32).min(capture.width - 1);
    let step = (4.0 * scale) as i32;
    let level = title.center().1;
    let track = (0..8).find_map(|down| track_before(capture, right, level + down * step, scale))?;
    // The rows of pixels the line is drawn on, at a point no knob is: the
    // press goes on the middle of them.
    let ground = capture.pixel((right + (8.0 * scale) as i32).min(capture.width - 1), track.y);
    let differs = |x: i32, y: i32| capture.pixel(x, y).iter().zip(ground).any(|(part, ground)| (i32::from(*part) - i32::from(ground)).abs() > 24);
    let at = [track.left + track.width / 4, track.left + track.width * 3 / 4];
    let rows: Vec<i32> = (track.y - 2 * step..=track.y + 2 * step).filter(|&y| at.iter().all(|&x| differs(x, y))).collect();
    let y = match (rows.first(), rows.last()) {
        (Some(first), Some(last)) => (first + last) / 2,
        _ => track.y,
    };
    Some(Track { y, ..track })
}

/// The first long run of pixels that are not the card's own, going left
/// from `right` on the row `y`.
fn track_before(capture: &Capture, right: i32, y: i32, scale: f32) -> Option<Track> {
    let value = Line { text: String::new(), x: right, y, right, bottom: y };
    let ground = capture.pixel((value.right + (8.0 * scale) as i32).min(capture.width - 1), y);
    // The line is a few pixels thick, and may not be level with the
    // middle of the words to the pixel.
    let reach = (4.0 * scale) as i32;
    let drawn = |x: i32| {
        (y - reach..=y + reach).any(|y| capture.pixel(x, y).iter().zip(ground).any(|(part, ground)| (i32::from(*part) - i32::from(ground)).abs() > 24))
    };
    // A run ends where this much of the card shows through.
    let apart = (6.0 * scale) as i32;
    let (mut right, mut left, mut clear) = (None, 0, 0);
    for x in (value.right - (400.0 * scale) as i32..=value.right).rev() {
        if drawn(x) {
            right.get_or_insert(x);
            (left, clear) = (x, 0);
            continue;
        }
        clear += 1;
        if clear == apart
            && let Some(end) = right.take()
            && end - left > (150.0 * scale) as i32
        {
            return Some(Track { left, width: end - left + 1, y });
        }
    }
    None
}

/// How wide Discord's colour picker is, in Phoenix's own pixels.
const PICKER_WIDTH: f32 = 220.0;

/// Discord's colour picker in a capture: its strip of hues, and over that
/// the square a colour's saturation and brightness are picked in.
#[derive(Clone, Copy)]
struct Picker {
    hues: Track,
    top: i32,
    bottom: i32,
}

impl Picker {
    /// The point of the square for a colour this saturated and this
    /// bright, each 0 to 1.
    fn at(&self, saturation: f32, brightness: f32) -> (i32, i32) {
        let x = self.hues.left + (saturation * (self.hues.width - 1) as f32).round() as i32;
        (x, self.top + ((1.0 - brightness) * (self.bottom - self.top) as f32).round() as i32)
    }

    /// The point of the strip for a hue this far along it, 0 to 1.
    fn hue(&self, along: f32) -> (i32, i32) {
        (self.hues.left + (along * (self.hues.width - 1) as f32).round() as i32, self.hues.y)
    }
}

/// Discord's colour picker under row `below` of a capture, right of
/// `from`: the strip is the rows that run from red through green to blue,
/// and the square is over it, black at its foot and white at its head on
/// the side where colours have no saturation.
fn picker_under(capture: &Capture, below: i32, from: i32) -> Option<Picker> {
    let strong = |x: i32, y: i32| {
        let [red, green, blue] = capture.pixel(x, y);
        i32::from(red.max(green).max(blue)) - i32::from(red.min(green).min(blue)) > 150
    };
    let strip = |y: i32| {
        let left = (from..capture.width - 1).find(|&x| strong(x, y))?;
        let right = (left..(left + 900).min(capture.width - 1)).rev().find(|&x| strong(x, y))?;
        let width = right - left + 1;
        // A third of the way along the hues are green, two thirds blue;
        // the knob may stand on either, so each is looked for nearby.
        let near = |along: f32, like: fn([u8; 3]) -> bool| {
            (-12..=12).step_by(6).any(|aside| like(capture.pixel(left + (along * width as f32) as i32 + aside, y)))
        };
        let green = |[red, green, blue]: [u8; 3]| green > 200 && red < 120 && blue < 120;
        let blue = |[red, green, blue]: [u8; 3]| blue > 200 && red < 120 && green < 120;
        (width > 120 && near(1.0 / 3.0, green) && near(2.0 / 3.0, blue)).then_some((left, width))
    };
    let first = (below..capture.height - 1).find(|&y| strip(y).is_some())?;
    let last = (first..capture.height - 1).take_while(|&y| strip(y).is_some()).last()?;
    let (left, width) = strip((first + last) / 2)?;
    // Up the side without saturation: past the gap, black, then lighter
    // and lighter to white, and then whatever the picker lies on.
    let x = left + (width / 40).max(3);
    let light = |y: i32| i32::from(capture.pixel(x, y).into_iter().max().unwrap_or(0));
    let bottom = (first - 60..first).rev().find(|&y| light(y) < 14)?;
    let mut top = bottom;
    while top > bottom - 600 && light(top - 1) >= light(top) - 60 {
        top -= 1;
    }
    (bottom - top > 60 && light(top) > 200).then_some(Picker { hues: Track { left, width, y: (first + last) / 2 }, top, bottom })
}

/// The run of pixels on row `y` whose colour `like` passes, right of `from`.
fn run_of(capture: &Capture, y: i32, from: i32, to: i32, like: impl Fn([u8; 3]) -> bool) -> Option<(i32, i32)> {
    let left = (from..to).find(|&x| like(capture.pixel(x, y)))?;
    let right = (left..to).take_while(|&x| like(capture.pixel(x, y))).last()?;
    Some((left, right))
}

/// The lines that read `text`, loosely.
fn reading<'a>(lines: &'a [Line], text: &str) -> impl Iterator<Item = &'a Line> {
    let wanted = loose(text);
    lines.iter().filter(move |line| loose(&line.text) == wanted)
}

/// Wherever the words `label` are in the window, saved as `name`: buttons
/// side by side are read as one line, so each run of a line's words that
/// reads `label` is one.
fn labels(ui: &Ui, label: &str, name: &str) -> Result<Vec<Line>> {
    let capture = screen::capture(ui.window)?;
    capture.save(&ui.captures.join(format!("{name}.bmp")));
    let wanted = loose(label);
    let count = label.split_whitespace().count().max(1);
    let mut found = Vec::new();
    for (_, words) in screen::read_words(&capture)? {
        for run in words.windows(count) {
            let text: String = run.iter().map(|word| word.text.as_str()).collect();
            if loose(&text) == wanted {
                let (first, last) = (&run[0], &run[count - 1]);
                found.push(Line { text, x: first.x, y: first.y.min(last.y), right: last.right, bottom: first.bottom.max(last.bottom) });
            }
        }
    }
    // Reading the whole window drops the label of a button now and then.
    found.extend(ui.read_closely(&capture)?.into_iter().filter(|line| loose(&line.text) == wanted));
    Ok(found)
}

/// Clicks the button labelled `label` that `which` picks among those in
/// the window, once there is one.
fn press_where(ui: &Ui, label: &str, name: &str, which: impl Fn(&[Line]) -> Option<Line>) -> Result {
    let button = until(&format!("the {label} button; see {name}.bmp"), || which(&labels(ui, label, name).ok()?))?;
    let (x, y) = button.center();
    screen::click(ui.window, x, y);
    Ok(())
}

/// Clicks the one button labelled `label`.
fn press(ui: &Ui, label: &str, name: &str) -> Result {
    press_where(ui, label, name, |found| found.first().cloned())
}

/// A zip with one file in it, stored as it is.
fn zipped(name: &str, bytes: &[u8]) -> Vec<u8> {
    // CRC-32, as zips have it.
    let crc = !bytes.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 })
    });
    let (size, length) = (bytes.len() as u32, name.len() as u16);
    // What both headers say alike: version 2.0, no flags, stored, a date,
    // then the sums and lengths.
    let mut about = Vec::new();
    for number in [20u16, 0, 0, 0, 0x21] {
        about.extend(number.to_le_bytes());
    }
    for number in [crc, size, size] {
        about.extend(number.to_le_bytes());
    }
    about.extend(length.to_le_bytes());
    about.extend(0u16.to_le_bytes());
    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend(&about);
    zip.extend(name.as_bytes());
    zip.extend(bytes);
    let directory = zip.len() as u32;
    zip.extend(b"PK\x01\x02\x14\x00");
    zip.extend(&about);
    zip.extend([0; 14]);
    zip.extend(name.as_bytes());
    let length = zip.len() as u32 - directory;
    zip.extend(b"PK\x05\x06\x00\x00\x00\x00\x01\x00\x01\x00");
    zip.extend(length.to_le_bytes());
    zip.extend(directory.to_le_bytes());
    zip.extend([0; 2]);
    zip
}

/// Gives Windows' file dialog titled `title` the file `file`.
fn choose_file(ui: &Ui, title: &str, file: &Path) -> Result {
    let dialog = until(&format!("the {title} dialog"), || screen::find_titled(ui.phoenix.pid, title))?;
    thread::sleep(Duration::from_secs(1));
    let Some(name_box) = screen::file_name_box(dialog) else {
        screen::press_button(dialog, "Cancel");
        return Err(format!("the {title} dialog has no file name box"));
    };
    let typed = file.display().to_string();
    screen::clear_text(name_box);
    screen::type_text(name_box, &typed);
    thread::sleep(Duration::from_secs(1));
    if screen::text_of(name_box) != typed {
        screen::press_button(dialog, "Cancel");
        return Err(format!("the file name did not take in the {title} dialog; cancelled"));
    }
    screen::press_enter(name_box);
    Ok(())
}

pub fn run() -> Result {
    files::build()?;
    let home = files::test_home("theme-editor")?;
    let themes = home.join("themes");
    let text = |error: std::io::Error| error.to_string();
    // One of the themes that come with it, beside what is made.
    let aurora = themes.join("aurora");
    fs::create_dir_all(&aurora).map_err(text)?;
    for file in crate::install::theme_files(&files::root().join("themes").join("aurora"))? {
        fs::copy(&file, aurora.join(file.file_name().expect("a file"))).map_err(text)?;
    }
    // What the dialogs are pointed at, outside the themes folder.
    let elsewhere = home.join("elsewhere");
    fs::create_dir_all(&elsewhere).map_err(text)?;
    fs::write(elsewhere.join("sky.bmp"), crate::backdrop::bmp(64, 36, [0x20, 0x40, 0x80])).map_err(text)?;
    fs::write(
        elsewhere.join("theme.json"),
        r##"{ "name": "Brought In", "palette": { "background": "#102030", "accent": "#ffcc00" } }"##,
    )
    .map_err(text)?;

    let phoenix = Phoenix::launch(&home, &[])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let ui = Ui { window, captures: home.join("captures"), phoenix: &phoenix };
    fs::create_dir_all(&ui.captures).map_err(text)?;
    let result = tour(&ui, &themes, &elsewhere);
    println!("Captures: {}", ui.captures.display());
    result?;
    // Nothing the editor did was a fault, and what it made reads well.
    let log = phoenix.log();
    let wrong: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("hard to read") || (line.contains("ERROR") && (line.contains("[theme]") || line.contains("[settings]"))))
        .collect();
    if !wrong.is_empty() {
        return Err(format!("the host's log has {} lines that should not be there:\n{}", wrong.len(), wrong.join("\n")));
    }
    // The image was read once: dimming it is not choosing it again.
    let decoded = log.lines().filter(|line| line.contains("[theme] background ") && line.contains("sky.bmp")).count();
    if decoded != 1 {
        return Err(format!("the theme's image was decoded {decoded} times, for one image chosen and then dimmed"));
    }
    Ok(())
}

fn tour(ui: &Ui, themes: &Path, elsewhere: &Path) -> Result {
    let is = |wanted: &'static str| move |text: &str| loose(text) == loose(wanted);
    ui.open_settings()?;
    ui.group_in_view("settings")?;
    ui.open("Themes")?;
    ui.wait_for(is("New theme"), "the Themes page", "themes")?;

    // A new theme is made from two colours, chosen and opened.
    ui.press("New theme", "themes")?;
    ui.wait_for(is("Main colours"), "the editor", "editor-new")?;
    let id = "my-theme";
    until("the new theme's file", || manifest(themes, id).filter(|made| colour(made, "/palette/accent").is_some()))?;
    let active = fs::read_to_string(themes.join(".active")).unwrap_or_default();
    if active.trim() != id {
        return Err(format!("the new theme is not the one chosen: .active reads {:?}", active.trim()));
    }
    println!("New theme made a theme from two colours, chose it and opened its editor.");

    // Its name, typed where the page's title is.
    let title = until("the theme's name at the page's head", || reading(&ui.read("editor-name").ok()?.1, "My theme").min_by_key(|line| line.y).cloned())?;
    ui.type_parts(&title, &["Dusk Test"]);
    until("the name in the file", || manifest(themes, id).filter(|made| made["name"] == "Dusk Test"))?;
    ui.wait_for(is("Dusk Test"), "the name at the page's head", "editor-named")?;

    // A colour, typed: the file has it, its swatch shows it, and Phoenix
    // is drawn with it, which the tab that is chosen shows.
    ui.type_beside("Accent", "#ff8800", "editor-accent")?;
    until("the accent in the file", || manifest(themes, id).filter(|made| colour(made, "/palette/accent") == Some([0xff, 0x88, 0x00])))?;
    let orange = |[red, green, blue]: [u8; 3]| red > 235 && (110..165).contains(&green) && blue < 40;
    let (swatch, accent_row) = until("the accent's swatch in orange", || {
        let (capture, lines) = ui.read("editor-accent-set").ok()?;
        let row = reading(&lines, "Accent").min_by_key(|line| line.y)?.clone();
        let y = row.center().1;
        run_of(&capture, y, row.right, capture.width - 1, orange).filter(|(left, right)| right - left > 20).map(|swatch| (swatch, row))
    })?;
    let warm = |[red, green, blue]: [u8; 3]| red > green && green > blue && i32::from(red) - i32::from(blue) > 90;
    until("the chosen tab in the accent", || {
        let (capture, lines) = ui.read("editor-accent-shown").ok()?;
        let tab = reading(&lines, "Colours").min_by_key(|line| line.y)?;
        warm(capture.pixel(tab.x - 8, tab.center().1)).then_some(())
    })?;
    println!("A colour typed is saved, shown on its swatch, and drawn by Phoenix at once.");

    // Its swatch opens Discord's colour picker under it.
    let background = until("the Background row", || {
        let (_, lines) = ui.read("editor-rows").ok()?;
        reading(&lines, "Background").filter(|line| (line.x - accent_row.x).abs() < 12).min_by_key(|line| line.y).cloned()
    })?;
    screen::click(ui.window, (swatch.0 + swatch.1) / 2, background.center().1);
    let picker = until("the colour picker under the colour; see editor-picker.bmp", || {
        let (capture, _) = ui.read("editor-picker").ok()?;
        picker_under(&capture, background.bottom, accent_row.x - 20)
    })?;
    let ground = || manifest(themes, id).and_then(|made| colour(&made, "/palette/background"));
    // A click in the square picks the colour there: that saturated, and
    // that bright.
    let (x, y) = picker.at(0.8, 0.7);
    screen::click(ui.window, x, y);
    until("the colour clicked in the square; see editor-picked.bmp", || {
        let _ = ui.read("editor-picked");
        let [red, green, blue] = ground()?.map(f32::from);
        let (most, least) = (red.max(green).max(blue), red.min(green).min(blue));
        ((most / 255.0 - 0.7).abs() < 0.07 && most > 0.0 && ((most - least) / most - 0.8).abs() < 0.07).then_some(())
    })?;
    // A drag along the hues shows where it is while the button is held,
    // without saving, and saves where it is let go.
    let before = ground().map(hsl).ok_or("the theme has no background")?;
    screen::press_and_hold(ui.window, picker.hue(0.15), picker.hue(0.5));
    thread::sleep(Duration::from_millis(900));
    let (held, lines) = ui.read("editor-dragging")?;
    let shown = reading(&lines, "Background")
        .filter(|line| (line.x - accent_row.x).abs() < 12)
        .min_by_key(|line| line.y)
        .map(|row| held.pixel((swatch.0 + swatch.1) / 2, row.center().1));
    let saved = ground().map(hsl).ok_or("the theme has no background")?;
    screen::release(ui.window, picker.hue(0.5));
    let cyan = |[red, green, blue]: [u8; 3]| i32::from(green) - i32::from(red) > 20 && i32::from(blue) - i32::from(red) > 20;
    if !shown.is_some_and(cyan) {
        return Err(format!("while the hue was dragged its swatch read {shown:?}, not a cyan; see editor-dragging.bmp"));
    }
    if (saved[0] - before[0]).abs() > 1.0 {
        return Err(format!("a drag was saved before it was let go: hue {} became {}", before[0], saved[0]));
    }
    until("the hue dragged to", || ground().map(hsl).filter(|[hue, _, _]| (hue - 180.0).abs() < 14.0))?;
    println!("Discord's colour picker sets a colour where it is clicked, follows a drag, and saves when let go.");

    // Every colour is found by the search, set, and given back.
    ui.press("Every colour", "editor-tabs")?;
    ui.wait_for(is("All colours"), "the list of every colour", "editor-every")?;
    ui.search("Search every colour", "text-link", "editor-every")?;
    ui.wait_for(is("text-link"), "the colour searched for", "editor-found")?;
    ui.type_beside("text-link", "#00ff00", "editor-found")?;
    until("the colour typed in the file", || manifest(themes, id).filter(|made| colour(made, "/colors/text-link") == Some([0, 0xff, 0])))?;
    ui.press("Reset", "editor-own")?;
    until("the colour given back", || manifest(themes, id).filter(|made| made.pointer("/colors/text-link").is_none()))?;
    println!("Any colour is found by the search, set by itself, and given back by Reset.");

    // A number's slider, and its Reset; a font from a dropdown.
    ui.press("Shape and text", "editor-tabs")?;
    ui.wait_for(is("Corners"), "the shape and text", "editor-shape")?;
    let scale = picker.hues.width as f32 / PICKER_WIDTH;
    let number = |title: &str, name: &str| -> Result<Track> {
        ui.wait_for(|text| loose(text) == loose(title), &format!("the {title} row"), name)?;
        until(&format!("the {title} slider; see {name}.bmp"), || {
            let (capture, lines) = ui.read(name).ok()?;
            let row = reading(&lines, title).min_by_key(|line| line.y)?;
            // What a slider is at is written after it, level with it.
            let at = lines
                .iter()
                .filter(|line| line.text.ends_with('%') && line.x > row.right)
                .min_by_key(|line| (line.center().1 - row.center().1).abs())
                .filter(|at| (at.center().1 - row.center().1).abs() < 26);
            at.and_then(|at| slider_before(&capture, at, scale)).or_else(|| slider_beside(&capture, row, scale))
        })
    };
    let strength = number("Saturation", "editor-shape")?;
    let (x, y) = strength.middle();
    screen::click(ui.window, x, y);
    let half = |made: &Value| made["saturation"].as_f64().is_some_and(|saturation| (saturation - 0.5).abs() < 0.05);
    until("the saturation in the file", || manifest(themes, id).filter(half))?;
    ui.press("Reset", "editor-saturation")?;
    until("the saturation given back", || manifest(themes, id).filter(|made| made.get("saturation").is_none()))?;
    ui.scroll_to("Code", true, "editor-fonts")?;
    ui.choose("Code", "consol", "Consolas", "editor-font")?;
    until("the font in the file", || manifest(themes, id).filter(|made| made.pointer("/fonts/code").and_then(Value::as_str) == Some("Consolas")))?;
    println!("A slider sets a number and Reset takes it out; a dropdown sets a font.");

    // An image, chosen in Windows' own dialog, is copied in and shown.
    let (x, y) = ui.scroll_to("Background", false, "editor-tabs")?.center();
    screen::click(ui.window, x, y);
    press(ui, "Choose image", "editor-background")?;
    choose_file(ui, "Choose a background image", &elsewhere.join("sky.bmp"))?;
    until("the image in the file", || {
        manifest(themes, id).filter(|made| made.pointer("/background/image").and_then(Value::as_str) == Some("sky.bmp") && themes.join(id).join("sky.bmp").is_file())
    })?;
    ui.wait_for(is("Fit"), "how the image is shown", "editor-image")?;
    let dim = number("Dim", "editor-image")?;
    let (x, y) = dim.middle();
    screen::click(ui.window, x, y);
    let dimmed = |made: &Value| made.pointer("/background/dim").and_then(Value::as_f64).is_some_and(|dim| (dim - 0.5).abs() < 0.05);
    until("the dim in the file", || manifest(themes, id).filter(dimmed))?;
    thread::sleep(Duration::from_secs(2));
    ui.read("editor-image-shown")?;
    println!("An image chosen in the dialog is copied into the theme and drawn behind Phoenix.");

    // A copy, which is then removed; a theme brought in; and one that names
    // its own colours remade from three.
    ui.scroll_to("Duplicate", true, "editor-end")?;
    press(ui, "Duplicate", "editor-end")?;
    let copy = themes.join("dusk-test-copy");
    until("the copy's folder", || (copy.join("theme.json").is_file() && copy.join("sky.bmp").is_file()).then_some(()))?;
    ui.wait_for(is("Dusk Test copy"), "the copy's own page", "editor-copied")?;
    ui.open("Themes")?;
    ui.wait_for(is("Dusk Test copy"), "the copy's card", "themes-copy")?;
    ui.edit_theme("Dusk Test copy", "themes-copy")?;
    ui.scroll_to("Move to Recycle Bin", true, "editor-copy")?;
    if !copy.exists() {
        return Err("the theme was removed before it was asked for".into());
    }
    press(ui, "Move to Recycle Bin", "editor-copy")?;
    until("the copy gone", || (!copy.exists()).then_some(()))?;
    ui.wait_for(is("New theme"), "the Themes page once a theme is removed", "themes-removed")?;
    let noted = fs::read_to_string(themes.join(".removed")).unwrap_or_default();
    if !noted.lines().any(|line| line == "dusk-test-copy") {
        return Err(format!("the theme removed is not noted for the installer: .removed reads {noted:?}"));
    }
    ui.gone("Dusk Test copy", "the removed theme's card is still shown", "themes-removed")?;
    println!("A theme is copied from its page, and moved to the Recycle Bin from it.");

    press(ui, "Import", "themes-removed")?;
    choose_file(ui, "Import a theme", &elsewhere.join("theme.json"))?;
    ui.wait_for(is("Brought In"), "the card of the theme brought in", "themes-imported")?;
    if !themes.join("brought-in").join("theme.json").is_file() {
        return Err("the theme brought in has no folder of its own".into());
    }
    println!("Import brings a theme in from the file chosen.");

    // A theme's zip put in the folder is unpacked by itself, and gone.
    let zip = themes.join("Zipped Theme.zip");
    fs::write(&zip, zipped("theme.json", br##"{ "name": "Zipped Up", "palette": { "background": "#301020", "accent": "#66ccff" } }"##)).map_err(|error| error.to_string())?;
    ui.wait_for(is("Zipped Up"), "the card of the theme in the zip", "themes-zipped")?;
    until("the zip gone", || (!zip.exists()).then_some(()))?;
    println!("A theme's zip dropped in the folder becomes a theme by itself.");

    ui.edit_theme("Aurora", "themes-imported")?;
    ui.wait_for(is("Make it from three colours"), "the editor of a theme that names its colours", "editor-aurora")?;
    press(ui, "Remake", "editor-aurora")?;
    ui.wait_for(|text| text.starts_with("Replace its ") && text.ends_with('?'), "the question before its colours go", "editor-remake")?;
    // The button, not the first word of the question: the one furthest right.
    press_where(ui, "Replace", "editor-remake", |found| found.iter().max_by_key(|line| line.x).cloned())?;
    until("Aurora made from three colours", || {
        manifest(themes, "aurora").filter(|made| made.get("colors").is_none() && colour(made, "/palette/background").is_some())
    })?;
    ui.wait_for(is("Accent"), "its three colours", "editor-remade")?;
    println!("A theme that names every colour is remade from its background, accent and text.");
    Ok(())
}
