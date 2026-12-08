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
    /// The point `along` the line where a press sets it to `along`: the
    /// knob's middle follows the mouse, half a knob inside the line's ends.
    fn at(&self, along: f32) -> (i32, i32) {
        let knob = self.width as f32 * 16.0 / PICKER_LINE;
        (self.left + (knob / 2.0 + along * (self.width as f32 - knob)).round() as i32, self.y)
    }
}

/// How long the line of a colour's slider and of a number's is, in
/// Phoenix's own pixels, and how far inside its button a line starts.
const PICKER_LINE: f32 = 280.0;
const NUMBER_LINE: f32 = 200.0;
const INSET: f32 = 10.0;

/// The hue slider's line, right of its name: the run of strong colours
/// on its row.
fn hue_track(capture: &Capture, name: &Line) -> Option<Track> {
    let from = name.right + 8;
    let to = (from + 900).min(capture.width - 1);
    // The line is a few pixels tall, about the middle of its name's.
    let middle = name.center().1;
    (middle - 8..=middle + 8)
        .filter_map(|y| {
            let strong = |x: i32| {
                let [red, green, blue] = capture.pixel(x, y);
                i32::from(red.max(green).max(blue)) - i32::from(red.min(green).min(blue)) > 150
            };
            let left = (from..to).find(|&x| strong(x))?;
            let right = (left..to).rev().find(|&x| strong(x))?;
            (right - left > 120).then_some(Track { left, width: right - left + 1, y })
        })
        .max_by_key(|track| track.width)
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

/// Clicks the small button labelled `label` on the card of the theme
/// named `theme`: the nearest one under its name.
fn press_on_card(ui: &Ui, theme: &str, label: &str, name: &str) -> Result {
    let title = ui.wait_for(|text| loose(text) == loose(theme), &format!("{theme}'s card"), name)?;
    press_where(ui, label, name, |found| {
        found
            .iter()
            .filter(|line| line.y > title.y && line.y - title.y < 130 && line.right > title.x - 20 && line.x - title.x < 420)
            .min_by_key(|line| (line.y - title.y) + (line.x - title.x).abs())
            .cloned()
    })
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

    // Its name, typed.
    ui.type_beside("Name", "Dusk Test", "editor-name")?;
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

    // Its swatch opens the sliders under it.
    let background = until("the Background row", || {
        let (_, lines) = ui.read("editor-rows").ok()?;
        reading(&lines, "Background").filter(|line| (line.x - accent_row.x).abs() < 12).min_by_key(|line| line.y).cloned()
    })?;
    screen::click(ui.window, (swatch.0 + swatch.1) / 2, background.center().1);
    let hue_name = ui.wait_for(is("Hue"), "the sliders under the colour", "editor-picker")?;
    let (hue, saturation, lightness) = until("the three sliders", || {
        let (capture, lines) = ui.read("editor-picker").ok()?;
        let hue = hue_track(&capture, reading(&lines, "Hue").next()?)?;
        let row = |name: &str| reading(&lines, name).next().map(|line| Track { y: line.center().1, ..hue });
        Some((hue, row("Saturation")?, row("Lightness")?))
    })?;
    let _ = hue_name;
    let ground = || manifest(themes, id).and_then(|made| colour(&made, "/palette/background")).map(hsl);
    // A click on a track sets the value there.
    let (x, y) = saturation.at(0.8);
    screen::click(ui.window, x, y);
    until("the saturation clicked", || ground().filter(|[_, saturation, _]| (saturation - 0.8).abs() < 0.06))?;
    let (x, y) = lightness.at(0.3);
    screen::click(ui.window, x, y);
    until("the lightness clicked", || ground().filter(|[_, _, lightness]| (lightness - 0.3).abs() < 0.05))?;
    // A drag shows where it is while the button is held, without saving,
    // and saves where it is let go.
    let before = ground().ok_or("the theme has no background")?;
    screen::press_and_hold(ui.window, hue.at(0.15), hue.at(0.5));
    thread::sleep(Duration::from_millis(900));
    let (held, lines) = ui.read("editor-dragging")?;
    let shown = reading(&lines, "Background")
        .filter(|line| (line.x - accent_row.x).abs() < 12)
        .min_by_key(|line| line.y)
        .map(|row| held.pixel((swatch.0 + swatch.1) / 2, row.center().1));
    let saved = ground().ok_or("the theme has no background")?;
    screen::release(ui.window, hue.at(0.5));
    let cyan = |[red, green, blue]: [u8; 3]| i32::from(green) - i32::from(red) > 20 && i32::from(blue) - i32::from(red) > 20;
    if !shown.is_some_and(cyan) {
        return Err(format!("while the hue was dragged its swatch read {shown:?}, not a cyan; see editor-dragging.bmp"));
    }
    if (saved[0] - before[0]).abs() > 1.0 {
        return Err(format!("a drag was saved before it was let go: hue {} became {}", before[0], saved[0]));
    }
    until("the hue dragged to", || ground().filter(|[hue, _, _]| (hue - 180.0).abs() < 14.0))?;
    println!("A colour's sliders set it where they are clicked, follow a drag, and save when let go.");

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
    let scale = hue.width as f32 / PICKER_LINE;
    let number = |title: &str, name: &str| -> Result<Track> {
        ui.wait_for(|text| loose(text) == loose(title), &format!("the {title} row"), name)?;
        until(&format!("the {title} slider"), || {
            let (_, lines) = ui.read(name).ok()?;
            let row = reading(&lines, title).min_by_key(|line| line.y)?;
            // What a slider is at is written after it, every one from the
            // same place across the page: the nearest that was read says
            // where this one's is. A value as short as "0%" may not be.
            let at = lines
                .iter()
                .filter(|line| line.text.ends_with('%') && line.x > row.right)
                .min_by_key(|line| (line.center().1 - row.center().1).abs())?;
            // The slider is level with the gap between the row's title
            // and the line under it.
            let y = if (at.center().1 - row.center().1).abs() < 26 { at.center().1 } else { row.bottom + (3.0 * scale) as i32 };
            // The line ends inside its button, which the gap before the
            // value comes after.
            let width = (NUMBER_LINE * scale) as i32;
            Some(Track { left: at.x - ((10.0 + INSET) * scale) as i32 - width, width, y })
        })
    };
    let strength = number("Saturation", "editor-shape")?;
    let (x, y) = strength.at(0.5);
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
    let (x, y) = dim.at(0.5);
    screen::click(ui.window, x, y);
    let dimmed = |made: &Value| made.pointer("/background/dim").and_then(Value::as_f64).is_some_and(|dim| (dim - 0.5).abs() < 0.05);
    until("the dim in the file", || manifest(themes, id).filter(dimmed))?;
    thread::sleep(Duration::from_secs(2));
    ui.read("editor-image-shown")?;
    println!("An image chosen in the dialog is copied into the theme and drawn behind Phoenix.");

    // On the Themes page: a copy, which is then removed; a theme brought
    // in; and one that names its own colours remade from three.
    ui.open("Themes")?;
    ui.wait_for(is("New theme"), "the Themes page", "themes-after")?;
    press_on_card(ui, "Dusk Test", "Duplicate", "themes-after")?;
    ui.wait_for(is("Dusk Test copy"), "the copy's card", "themes-copy")?;
    let copy = themes.join("dusk-test-copy");
    until("the copy's folder", || (copy.join("theme.json").is_file() && copy.join("sky.bmp").is_file()).then_some(()))?;
    press_on_card(ui, "Dusk Test copy", "Remove", "themes-copy")?;
    let asked = ui.wait_for(|text| loose(text).starts_with(&loose("To the Recycle Bin")), "the question before a theme is removed", "themes-asked")?;
    if !copy.exists() {
        return Err("the theme was removed before the question was answered".into());
    }
    // The Remove beside the question, not the one on another card. It is
    // the one button in the accent on the question's row, after Keep.
    let go = until("Remove beside the question; see themes-asked.bmp", || {
        let capture = screen::capture(ui.window).ok()?;
        capture.save(&ui.captures.join("themes-asked.bmp"));
        let y = asked.center().1;
        // Its label is drawn across the row: from the button's first
        // pixel in the accent to its last.
        let to = (asked.x + 900).min(capture.width - 1);
        let left = (asked.x..to).find(|&x| orange(capture.pixel(x, y)))?;
        let right = (left..(left + 260).min(to)).rev().find(|&x| orange(capture.pixel(x, y)))?;
        (right - left > 30).then_some(((left + right) / 2, y))
    })?;
    screen::click(ui.window, go.0, go.1);
    until("the copy gone", || (!copy.exists()).then_some(()))?;
    let noted = fs::read_to_string(themes.join(".removed")).unwrap_or_default();
    if !noted.lines().any(|line| line == "dusk-test-copy") {
        return Err(format!("the theme removed is not noted for the installer: .removed reads {noted:?}"));
    }
    ui.gone("Dusk Test copy", "the removed theme's card is still shown", "themes-removed")?;
    println!("A theme is copied from its card, and removed from it once the question is answered.");

    press(ui, "Import", "themes-removed")?;
    choose_file(ui, "Import a theme", &elsewhere.join("theme.json"))?;
    ui.wait_for(is("Brought In"), "the card of the theme brought in", "themes-imported")?;
    if !themes.join("brought-in").join("theme.json").is_file() {
        return Err("the theme brought in has no folder of its own".into());
    }
    println!("Import brings a theme in from the file chosen.");

    press_on_card(ui, "Aurora", "Edit", "themes-imported")?;
    ui.wait_for(is("Make it from three colours"), "the editor of a theme that names its colours", "editor-aurora")?;
    press(ui, "Remake", "editor-aurora")?;
    ui.wait_for(is("Replace its colours?"), "the question before its colours go", "editor-remake")?;
    // The button, not the first word of the question: the one furthest right.
    press_where(ui, "Replace", "editor-remake", |found| found.iter().max_by_key(|line| line.x).cloned())?;
    until("Aurora made from three colours", || {
        manifest(themes, "aurora").filter(|made| made.get("colors").is_none() && colour(made, "/palette/background").is_some())
    })?;
    ui.wait_for(is("Accent"), "its three colours", "editor-remade")?;
    println!("A theme that names every colour is remade from its background, accent and text.");
    Ok(())
}
