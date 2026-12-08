//! `backdrop`: checks theme backgrounds on a separate Phoenix from captures
//! alone. A theme with see-through surfaces and a solid magenta image is active at
//! launch: it must still show once Phoenix has connected, with Phoenix's
//! interface over it, and redrawing parts of the window must leave no
//! traces. Switching the active theme by its `.active` file (as the Themes
//! page does) must remove and restore the image live, leaving Phoenix's own
//! window in between, an animated GIF must change colour by itself, and an
//! image must show although it is ready only after Phoenix has drawn, and
//! a theme whose image is damaged must leave no earlier image behind. A
//! theme that leaves `surfaces` at its default must show the image evenly
//! through the whole interface, a quarter strong. In a window wide enough
//! for the Friends page's Active Now cards, a theme with see-through
//! surfaces must leave cards over the panels solid, before and after the
//! pointer crosses them, not stacked over the panels' own see-through fill.

use crate::{
    files::{self, Result},
    phoenix::Phoenix,
    screen::{self, Capture, Line},
};
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HWND;

pub fn run() -> Result {
    files::build()?;
    let home = files::test_home("backdrop")?;
    let themes = home.join("themes");
    let image = bmp(64, 36, [0xff, 0x00, 0xff]);
    theme(&themes, "still", "magenta.bmp", &image, CLEAR_SURFACES)?;
    theme(&themes, "tinted", "magenta.bmp", &image, "")?;
    theme(&themes, "veiled", "magenta.bmp", &image, VEILED_SURFACES)?;
    // Magenta for 0.3 s, then cyan for 0.3 s.
    let pulse = gif([[0xff, 0x00, 0xff], [0x00, 0xff, 0xff]], 30, 1);
    theme(&themes, "animated", "pulse.gif", &pulse, CLEAR_SURFACES)?;
    // All magenta, in enough frames to take a while to decode.
    let frames = gif([[0xff, 0x00, 0xff]; 2], 30, SLOW_FRAMES);
    theme(&themes, "slow", "frames.gif", &frames, CLEAR_SURFACES)?;
    theme(&themes, "damaged", "damaged.png", b"\x89PNG\r\n\x1a\nnot an image", CLEAR_SURFACES)?;
    activate(&themes, Some("still"))?;
    let phoenix = Phoenix::launch(&home, &[])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    let shown = Instant::now();
    screen::send_to_back(window);
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let read = |name: &str| -> Result<Capture> {
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        Ok(capture)
    };
    let wait = |name: &str, what: &str, test: &dyn Fn(f32, f32) -> bool| -> Result {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut nudge = 0;
        loop {
            // A background window may not repaint on its own; a posted mouse
            // move makes it render a frame.
            nudge += 1;
            screen::hover(window, 40 + (nudge % 2) * 4, 40);
            thread::sleep(Duration::from_millis(150));
            let capture = read(name)?;
            let (magenta, cyan) = (share(&capture, magenta), share(&capture, cyan));
            if test(magenta, cyan) {
                println!("{what} ({:.0}% magenta, {:.0}% cyan).", magenta * 100.0, cyan * 100.0);
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "timed out waiting for {what}: {:.0}% magenta, {:.0}% cyan. Capture: {}\n{}",
                    magenta * 100.0,
                    cyan * 100.0,
                    captures.join(format!("{name}.bmp")).display(),
                    phoenix.log()
                ));
            }
            thread::sleep(Duration::from_millis(300));
        }
    };
    wait("still", "The background image shows behind Phoenix at launch", &|magenta, _| magenta > 0.3)?;
    // Direct3D takes the host's frame hooks out a few seconds in, about when
    // Phoenix connects; the image has to outlast that.
    while shown.elapsed() < Duration::from_secs(12) {
        screen::hover(window, 40, 40);
        thread::sleep(Duration::from_millis(500));
    }
    wait("kept", "The image is still there once Phoenix has connected", &|magenta, _| magenta > 0.3)?;
    let capture = read("interface")?;
    let sidebar = sidebar(&interface(&capture)?, &capture);
    println!("Phoenix's interface is drawn over the image.");
    traces(window, sidebar, &read, &captures)?;
    activate(&themes, Some("animated"))?;
    wait("gif-magenta", "The animated background showed its first colour", &|magenta, cyan| {
        magenta > 0.3 && cyan < 0.01
    })?;
    wait("gif-cyan", "The animated background moved to its next frame by itself", &|magenta, cyan| {
        cyan > 0.3 && magenta < 0.01
    })?;
    activate(&themes, None)?;
    wait("off", "Clearing the theme removed the image live", &|magenta, cyan| magenta < 0.01 && cyan < 0.01)?;
    restored(window, sidebar, &read, &captures)?;
    activate(&themes, Some("still"))?;
    wait("again", "Choosing a background theme again brought the image back live", &|magenta, _| magenta > 0.3)?;
    // Straight from an image to one that cannot be read: nothing of the
    // first may stay behind the second theme.
    activate(&themes, Some("damaged"))?;
    wait("damaged", "A theme whose image is damaged left no earlier image behind", &|magenta, cyan| {
        magenta < 0.01 && cyan < 0.01
    })?;
    phoenix.wait_for_log("could not load", 1, Duration::from_secs(10))?;
    activate(&themes, Some("still"))?;
    wait("after-damaged", "A good image shows again after a damaged one", &|magenta, _| magenta > 0.3)?;
    activate(&themes, None)?;
    wait("off-again", "Clearing the theme removed the image again", &|magenta, cyan| magenta < 0.01 && cyan < 0.01)?;
    rest(window);
    let plain = read("plain")?;
    // This one is still being decoded when Phoenix has drawn the theme's
    // colours, and nothing else makes Phoenix draw again.
    activate(&themes, Some("slow"))?;
    wait("slow", "A background that takes a while to decode showed once it was ready", &|magenta, _| {
        magenta > 0.3
    })?;
    activate(&themes, Some("tinted"))?;
    tinted(window, &plain, &read, &captures)?;
    activate(&themes, None)?;
    screen::resize(window, 1920, 1080);
    wait("wide-off", "Phoenix shows its own window at 1920x1080", &|magenta, cyan| magenta < 0.01 && cyan < 0.01)?;
    rest(window);
    let plain = read("wide-plain")?;
    activate(&themes, Some("veiled"))?;
    cards(window, &plain, &read, &captures)?;
    drop(phoenix);
    // What themes do besides an image, on a Phoenix of its own.
    crate::looks::run()
}

/// The first row of the DM sidebar, found by its text: the image must be
/// behind Phoenix's interface, not in place of it.
fn interface(capture: &Capture) -> Result<Line> {
    let lines = screen::read_text(capture)?;
    let count = lines.len();
    lines
        .into_iter()
        .find(|line| line.text == "Friends" && line.x < capture.width / 3)
        .ok_or_else(|| {
            format!("Phoenix's interface is missing over the image: {count} lines of text, no sidebar")
        })
}

/// An area of a capture: left, top, right, bottom.
type Area = (i32, i32, i32, i32);

/// The DM sidebar below its `first` row.
fn sidebar(first: &Line, capture: &Capture) -> Area {
    let left = (first.x - 40).max(0);
    (
        left,
        first.bottom + 16,
        (left + capture.width / 4).min(capture.width),
        capture.height * 17 / 20,
    )
}

/// Leaves the pointer away from the sidebar, as `wait` does, and lets
/// Phoenix draw.
fn rest(window: HWND) {
    screen::hover(window, 40, 40);
    thread::sleep(Duration::from_millis(700));
}

/// Scrolls the sidebar away and back, which makes Phoenix draw the whole
/// window from nothing.
fn scroll(window: HWND, (left, top, _, bottom): Area) {
    for notches in [-3, 3] {
        screen::scroll(window, left + 100, (top + bottom) / 2, notches);
        thread::sleep(Duration::from_millis(500));
    }
    rest(window);
}

/// Redrawing part of the window must leave no traces over the image: the DM
/// sidebar looks the same after the pointer has crossed its rows. A
/// rectangle redrawn without being cleared first would keep its old pixels
/// under the see-through surfaces.
fn traces(window: HWND, area: Area, read: &dyn Fn(&str) -> Result<Capture>, captures: &Path) -> Result {
    /// The share of the sidebar that may differ: a presence dot, not a row.
    const LIMIT: f32 = 0.005;
    /// The least of the sidebar the image shows through, between its rows.
    const CLEAR: f32 = 0.6;
    let (left, top, _, bottom) = area;
    let (mut share, mut clear) = (1.0, 0.0);
    // The sidebar is the account's own, and a status under a name may change
    // while this looks. Traces come back on every try: scrolling wipes them
    // and the pointer leaves them again.
    for _ in 0..4 {
        scroll(window, area);
        let before = read("traces-before")?;
        for y in (top..bottom).step_by(24) {
            screen::hover(window, left + 100, y);
            thread::sleep(Duration::from_millis(60));
        }
        rest(window);
        let after = read("traces-after")?;
        share = changed(&before, &after, area);
        // Both captures may hold the same traces, from redraws before them.
        clear = covered(&after, area, magenta);
        if share <= LIMIT && clear >= CLEAR {
            println!(
                "Hovering the DM sidebar's rows left no traces ({:.2}% changed, {:.0}% magenta).",
                share * 100.0,
                clear * 100.0
            );
            return Ok(());
        }
    }
    Err(format!(
        "redrawing left traces over the image: {:.1}% of the DM sidebar changed, and the image shows through {:.0}% of it. Captures: {} and {}",
        share * 100.0,
        clear * 100.0,
        captures.join("traces-before.bmp").display(),
        captures.join("traces-after.bmp").display(),
    ))
}

/// Without the image Phoenix's window must be its own again: what shows
/// after the image went is what Phoenix draws from nothing. A window left
/// as it was would still be see-through, down to the base colour.
fn restored(window: HWND, area: Area, read: &dyn Fn(&str) -> Result<Capture>, captures: &Path) -> Result {
    rest(window);
    let before = read("restored-before")?;
    scroll(window, area);
    let share = changed(&before, &read("restored-after")?, area);
    if share > 0.1 {
        return Err(format!(
            "Phoenix was not drawn again when the image went: {:.0}% of the DM sidebar changed once it was. Captures: {} and {}",
            share * 100.0,
            captures.join("restored-before.bmp").display(),
            captures.join("restored-after.bmp").display(),
        ));
    }
    println!("Phoenix draws its own window again without the image.");
    Ok(())
}

/// With `surfaces` at its default, three quarters, Phoenix's surfaces are
/// three parts their own colour (`plain`, captured without a theme) and one
/// part the image, however many of them Phoenix paints over one another.
/// The cards over them stay as they are: the Friends page lists what
/// friends are doing as cards, as many as there are that day, so how much
/// of the window is cards is not the test's to say.
fn tinted(window: HWND, plain: &Capture, read: &dyn Fn(&str) -> Result<Capture>, captures: &Path) -> Result {
    /// The share of the surfaces that may be neither: the inside of an
    /// avatar or an icon, what changed between the captures.
    const LIMIT: f32 = 0.05;
    /// The least of the surfaces the image shows through: the panels.
    const PANELS: f32 = 0.7;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        rest(window);
        let capture = read("tinted")?;
        let [even, solid] = surfaces(plain, &capture, 0.75);
        let neither = (1.0 - even - solid).max(0.0);
        if even >= PANELS && neither <= LIMIT {
            println!(
                "A theme with default surfaces shows the image evenly through the interface ({:.0}% of its surfaces a quarter image, {:.0}% cards that stay solid, {:.1}% neither).",
                even * 100.0,
                solid * 100.0,
                neither * 100.0
            );
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!(
                "a theme with default surfaces did not show the image evenly: {:.0}% of the interface's surfaces are a quarter image, {:.0}% are as without a theme and {:.1}% are neither. Captures: {} and {}",
                even * 100.0,
                solid * 100.0,
                neither * 100.0,
                captures.join("plain.bmp").display(),
                captures.join("tinted.bmp").display(),
            ));
        }
    }
}

/// With `surfaces` at a third or so, a card over the panels (the Friends
/// page's Active Now cards, which a wide window shows) stays solid, and
/// every surface is either that or as see-through as the panels: nothing
/// is in between, as a card stacked over a see-through panel would be. The
/// pointer crossing the cards and the friends changes nothing of that.
fn cards(window: HWND, plain: &Capture, read: &dyn Fn(&str) -> Result<Capture>, captures: &Path) -> Result {
    /// The share of the surfaces that may be in between: a tint of its own
    /// over the panels (the search field, the selected row), what changed
    /// between the captures. Cards stacked over the panels make a fifth.
    const LIMIT: f32 = 0.1;
    let check = |name: &str| -> Result<String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            rest(window);
            let capture = read(name)?;
            let shares = surfaces(plain, &capture, VEILED);
            let between = 1.0 - shares[0] - shares[1];
            let report = format!(
                "{:.0}% of the surfaces as see-through as the panels, {:.0}% solid, {:.1}% in between",
                shares[0] * 100.0,
                shares[1] * 100.0,
                between * 100.0
            );
            if shares[0] >= 0.5 && between <= LIMIT {
                return Ok(report);
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "surfaces over the panels were not solid: {report}. Captures: {} and {}",
                    captures.join("wide-plain.bmp").display(),
                    captures.join(format!("{name}.bmp")).display(),
                ));
            }
        }
    };
    let report = check("cards")?;
    println!("Cards over see-through panels stay solid ({report}).");
    for y in (plain.height / 8..plain.height * 15 / 16).step_by(30) {
        for x in (plain.width / 4..plain.width * 19 / 20).step_by(160) {
            screen::hover(window, x, y);
            thread::sleep(Duration::from_millis(30));
        }
    }
    let report = check("cards-hovered")?;
    println!("Hovering the friends and the cards keeps them so ({report}).");
    Ok(())
}

/// Of `plain`'s flat pixels (a surface, not text or the edge of anything),
/// the shares that in `veiled` are `opacity` of that colour over magenta,
/// and that are that colour alone.
fn surfaces(plain: &Capture, veiled: &Capture, opacity: f32) -> [f32; 2] {
    if (plain.width, plain.height) != (veiled.width, veiled.height) {
        return [0.0; 2];
    }
    let near = |a: [u8; 3], b: [u8; 3]| (0..3).all(|channel| a[channel].abs_diff(b[channel]) <= 2);
    let (mut flat, mut hits, mut solid) = (0usize, 0usize, 0usize);
    for y in 0..plain.height - 1 {
        for x in 0..plain.width - 1 {
            let own = plain.pixel(x, y);
            // Black is the window's frame, which is not Phoenix's to paint.
            if own == [0; 3] || !near(own, plain.pixel(x + 1, y)) || !near(own, plain.pixel(x, y + 1)) {
                continue;
            }
            flat += 1;
            let seen = veiled.pixel(x, y);
            let even = (0..3).all(|channel| {
                let image = if channel == 1 { 0.0 } else { 255.0 };
                (f32::from(own[channel]) * opacity + image * (1.0 - opacity) - f32::from(seen[channel])).abs() <= 12.0
            });
            hits += usize::from(even);
            solid += usize::from(!even && near(own, seen));
        }
    }
    [hits, solid].map(|count| count as f32 / flat.max(1) as f32)
}

/// The share of an area's pixels that differ visibly between two captures.
fn changed(a: &Capture, b: &Capture, (left, top, right, bottom): Area) -> f32 {
    if (a.width, a.height) != (b.width, b.height) || left >= right || top >= bottom {
        return 1.0;
    }
    let mut hits = 0;
    for y in top..bottom {
        for x in left..right {
            let (one, other) = (a.pixel(x, y), b.pixel(x, y));
            if (0..3).any(|channel| one[channel].abs_diff(other[channel]) > 12) {
                hits += 1;
            }
        }
    }
    hits as f32 / ((right - left) * (bottom - top)) as f32
}

/// The share of an area's pixels that `test` accepts.
fn covered(capture: &Capture, (left, top, right, bottom): Area, test: fn([u8; 3]) -> bool) -> f32 {
    if left >= right || top >= bottom {
        return 0.0;
    }
    let hits: usize = (top..bottom)
        .map(|y| (left..right).filter(|&x| test(capture.pixel(x, y))).count())
        .sum();
    hits as f32 / ((right - left) * (bottom - top)) as f32
}

fn magenta([red, green, blue]: [u8; 3]) -> bool {
    red > 170 && blue > 170 && green < 80
}

fn cyan([red, green, blue]: [u8; 3]) -> bool {
    green > 170 && blue > 170 && red < 80
}

/// The share of a grid of sample points that `test` accepts.
fn share(capture: &Capture, test: fn([u8; 3]) -> bool) -> f32 {
    let mut hits = 0;
    let mut total = 0;
    for y in (capture.height / 10..capture.height * 9 / 10).step_by(37) {
        for x in (capture.width / 10..capture.width * 9 / 10).step_by(37) {
            total += 1;
            if test(capture.pixel(x, y)) {
                hits += 1;
            }
        }
    }
    hits as f32 / total.max(1) as f32
}

/// How opaque the surfaces of the theme for the cards check stay.
const VEILED: f32 = 0.35;
const VEILED_SURFACES: &str = r#", "surfaces": 0.35"#;

/// Makes every main surface clear, whatever the base theme.
const CLEAR_SURFACES: &str = r#", "surfaces": 0"#;

/// A theme folder with a background image; `more` is further keys of
/// `background`.
fn theme(themes: &Path, id: &str, image: &str, bytes: &[u8], more: &str) -> Result {
    let folder = themes.join(id);
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    fs::write(folder.join(image), bytes).map_err(|error| error.to_string())?;
    fs::write(
        folder.join("theme.json"),
        format!(r#"{{ "name": "Backdrop {id}", "background": {{ "image": "{image}", "fit": "cover"{more} }} }}"#),
    )
    .map_err(|error| error.to_string())
}

/// Chooses the active theme as the Themes page saves it.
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

/// A 24-bit bottom-up BMP of one RGB colour.
pub(crate) fn bmp(width: u32, height: u32, [red, green, blue]: [u8; 3]) -> Vec<u8> {
    let row = (width * 3).next_multiple_of(4);
    let mut file = Vec::new();
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&(54 + row * height).to_le_bytes());
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&54u32.to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&(width as i32).to_le_bytes());
    file.extend_from_slice(&(height as i32).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&24u16.to_le_bytes());
    file.extend_from_slice(&[0; 24]);
    for _ in 0..height {
        let mut line: Vec<u8> = (0..width).flat_map(|_| [blue, green, red]).collect();
        line.resize(row as usize, 0);
        file.extend_from_slice(&line);
    }
    file
}

/// Pairs of frames in the GIF that is slow to decode.
const SLOW_FRAMES: usize = 6000;

/// A looping 1x1 GIF alternating between two colours every `delay`
/// hundredths of a second, in `pairs` pairs of frames.
fn gif(colours: [[u8; 3]; 2], delay: u8, pairs: usize) -> Vec<u8> {
    let mut file = b"GIF89a".to_vec();
    // 1x1 screen with a two-entry global palette.
    file.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]);
    file.extend(colours.concat());
    // Loop forever.
    file.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    // One pixel of each palette index: LZW clear, index, end with 2-bit codes.
    for data in [[0x44, 0x01], [0x4c, 0x01]].into_iter().cycle().take(pairs * 2) {
        file.extend_from_slice(&[0x21, 0xf9, 0x04, 0x00, delay, 0x00, 0x00, 0x00]);
        file.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        file.extend_from_slice(&[0x02, 0x02, data[0], data[1], 0x00]);
    }
    file.push(0x3b);
    file
}
