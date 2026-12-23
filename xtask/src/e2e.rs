//! `e2e`: drives a separate Phoenix's ProtonnCord settings and checks each
//! result from captures alone, without the desktop's mouse or keyboard.

use crate::{
    files::{self, Result},
    phoenix::{self, Phoenix},
    screen::{self, Capture, Line},
};
use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HWND;

/// The User Settings gear, 22×22 BGRA, cut from Phoenix's user panel.
const GEAR: &[u8] = include_bytes!("settings-gear.bgra");
const GEAR_SIZE: i32 = 22;

pub(crate) struct Ui<'a> {
    pub(crate) window: HWND,
    pub(crate) captures: PathBuf,
    pub(crate) phoenix: &'a Phoenix,
}

/// Opens the settings page of the plugin titled `title` in a check's
/// Phoenix, waits for a line `shown` accepts, and returns what the page
/// reads. The capture is saved as `<name>.bmp`.
pub(crate) fn plugin_page(
    phoenix: &Phoenix,
    window: HWND,
    captures: &std::path::Path,
    title: &str,
    shown: impl Fn(&str) -> bool,
    name: &str,
) -> Result<Vec<Line>> {
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    ui.open_settings()?;
    ui.group_in_view(&format!("{name}-settings"))?;
    ui.open("Plugins")?;
    ui.plugin_settings(title, &format!("{name}-plugins"))?;
    ui.wait_for(shown, &format!("{title}'s page"), name)?;
    Ok(ui.read(name)?.1)
}

/// On the plugin page that is open, types `text` in the text field of
/// the row titled `row`, in place of what it holds, and leaves the field.
pub(crate) fn type_in_row(phoenix: &Phoenix, window: HWND, captures: &std::path::Path, row: &str, text: &str, name: &str) -> Result {
    Ui { window, captures: captures.to_path_buf(), phoenix }.type_beside(row, text, name)
}

/// What the page that is open reads, looked at closely as well.
pub(crate) fn read_page(phoenix: &Phoenix, window: HWND, captures: &std::path::Path, name: &str) -> Result<Vec<Line>> {
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    let (capture, mut lines) = ui.read(name)?;
    lines.extend(ui.read_closely(&capture)?);
    Ok(lines)
}

/// Types `text` in the field that shows `field`, in place of what it holds.
pub(crate) fn type_in(phoenix: &Phoenix, window: HWND, captures: &std::path::Path, field: &Line, text: &str) {
    Ui { window, captures: captures.to_path_buf(), phoenix }.type_parts(field, &[text]);
}

/// On the plugin page that is open, types `text` in the last cell of a
/// table that is empty and says `hint`, and leaves it with Enter.
pub(crate) fn type_in_cell(phoenix: &Phoenix, window: HWND, captures: &std::path::Path, hint: &str, text: &str, name: &str) -> Result {
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (capture, mut lines) = ui.read(name)?;
        lines.extend(ui.read_closely(&capture)?);
        if let Some(cell) = lines.iter().filter(|line| loose(&line.text).starts_with(&loose(hint))).max_by_key(|line| line.y) {
            ui.type_parts(cell, &[text]);
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(ui.failure(&format!("no empty cell says {hint}"), name, &lines));
        }
        thread::sleep(Duration::from_millis(400));
    }
}

/// As [`type_in_row`], stopping between the `parts` for longer than a field
/// waits before it tells its plugin what is typed.
pub(crate) fn type_slowly_in_row(
    phoenix: &Phoenix,
    window: HWND,
    captures: &std::path::Path,
    row: &str,
    parts: &[&str],
    name: &str,
) -> Result {
    Ui { window, captures: captures.to_path_buf(), phoenix }.type_parts_beside(row, parts, name)
}

/// What the text field or dropdown of the row titled `row` shows, on the
/// plugin page that is open.
pub(crate) fn shown_in_row(phoenix: &Phoenix, window: HWND, captures: &std::path::Path, row: &str, name: &str) -> Result<String> {
    Ok(Ui { window, captures: captures.to_path_buf(), phoenix }.beside(row, name)?.text)
}

/// Chooses `option` in the dropdown of the row titled `row`, on the page
/// or in the menu that is open, typing `typed` in its search field first.
pub(crate) fn choose_in_row(
    phoenix: &Phoenix,
    window: HWND,
    captures: &std::path::Path,
    row: &str,
    typed: &str,
    option: &str,
    name: &str,
) -> Result {
    Ui { window, captures: captures.to_path_buf(), phoenix }.choose(row, typed, option, name)
}

/// Clicks the switch of the row titled `row`, on the page or in the menu
/// that is open.
pub(crate) fn toggle_row(phoenix: &Phoenix, window: HWND, captures: &std::path::Path, row: &str, name: &str) -> Result {
    Ui { window, captures: captures.to_path_buf(), phoenix }.toggle(row, name)
}

/// Opens one of Phoenix's own pages in User Settings, by the sidebar row
/// `row` names (left of the page, above the ProtonnCord group), waits for
/// a line `shown` accepts, and returns the capture and what the page reads.
/// The capture is saved as `<name>.bmp`.
pub(crate) fn phoenix_settings_page(
    phoenix: &Phoenix,
    window: HWND,
    captures: &std::path::Path,
    row: &str,
    shown: impl Fn(&str) -> bool,
    name: &str,
) -> Result<(Capture, Vec<Line>)> {
    let ui = Ui { window, captures: captures.to_path_buf(), phoenix };
    ui.open_settings()?;
    ui.wait_for(|text| loose(text) == loose("Edit Profiles"), "User Settings", &format!("{name}-settings"))?;
    let sidebar = format!("{name}-sidebar");
    let mut target = None;
    for _ in 0..8 {
        let (capture, lines) = ui.read(&sidebar)?;
        target = lines
            .iter()
            .filter(|line| line.center().0 < capture.width / 3)
            .find(|line| {
                loose(&line.text) == loose(row)
                    // OCR may read the row's icon as leading characters.
                    || line.text.to_ascii_lowercase().ends_with(&format!(" {}", row.to_ascii_lowercase()))
            })
            .cloned();
        if target.is_some() {
            break;
        }
        // Below the sidebar's fold: scroll it.
        screen::scroll(window, capture.width / 8, capture.height / 2, -3);
        thread::sleep(Duration::from_millis(700));
    }
    let target = target.ok_or_else(|| format!("no {row} row in the settings sidebar; see {sidebar}.bmp"))?;
    if loose(&target.text).contains(&loose("logout")) {
        return Err("refusing to click Log Out".into());
    }
    let (x, y) = target.center();
    screen::click(window, x, y);
    ui.wait_for(shown, &format!("the {row} page"), name)?;
    ui.read(name)
}

/// The End key.
const VK_END: usize = 0x23;

/// Whether a search field read as `line` shows `shown`: OCR may read the
/// magnifier before its words as a letter or two.
fn shows(line: &str, shown: &str) -> bool {
    line.strip_suffix(shown).is_some_and(|before| before.is_empty() || (before.ends_with(' ') && before.trim().chars().count() <= 2))
}

/// What a search field read as `line` holds: the line without the letter
/// its magnifier may be read as.
fn past_icon(line: &str) -> &str {
    match line.split_once(' ') {
        Some((icon, text)) if icon.chars().count() == 1 => text.trim_start(),
        _ => line,
    }
}

/// The line `line` of a search field without its magnifier, where the
/// magnifier was read as its first letter: from where the text is drawn,
/// found by the gap between the two, far wider than one between letters.
fn text_of(capture: &Capture, line: &Line) -> Line {
    /// The magnifier is no wider, and the text no nearer to it.
    const ICON: i32 = 28;
    const GAP: i32 = 6;
    let text = past_icon(&line.text);
    if text.len() == line.text.len() {
        return line.clone();
    }
    let differs = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).map(|(&a, b)| (i32::from(a) - i32::from(b)).abs()).sum::<i32>() > 60;
    let ground = capture.pixel((line.x - 5).max(0), line.center().1);
    let inked = |x: i32| (line.y..line.bottom).any(|y| differs(capture.pixel(x, y), ground));
    let first = (line.x - 2..line.right).find(|&x| inked(x)).unwrap_or(line.x);
    // The end of the magnifier, then the start of what follows the gap.
    let start = (first..(first + ICON).min(line.right))
        .find(|&x| (x..x + GAP).all(|x| !inked(x)))
        .and_then(|gap| (gap + GAP..line.right).find(|&x| inked(x)));
    Line { text: text.to_owned(), x: start.unwrap_or(line.x), ..line.clone() }
}

impl Ui<'_> {
    /// Captures the window, saves the capture under `name`, and reads it.
    pub(crate) fn read(&self, name: &str) -> Result<(Capture, Vec<Line>)> {
        let capture = screen::capture(self.window)?;
        capture.save(&self.captures.join(format!("{name}.bmp")));
        let lines = screen::read_parts(&capture)?;
        Ok((capture, lines))
    }

    pub(crate) fn failure(&self, what: &str, name: &str, lines: &[Line]) -> String {
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        format!(
            "{what}. Capture: {}\n{}",
            self.captures.join(format!("{name}.bmp")).display(),
            text.join("\n")
        )
    }

    /// The settings page of `capture` read once more, enlarged. Reading the
    /// whole window drops a word now and then, a card's title or the label
    /// of its button, that is read once the page is cut out and drawn
    /// twice the size.
    pub(crate) fn read_closely(&self, capture: &Capture) -> Result<Vec<Line>> {
        // Right of the settings sidebar, as far as the page's rows reach: in
        // a window no wider than settings, to its edge.
        let (left, right) =
            if capture.width > capture.height { (capture.width * 2 / 5, capture.width * 3 / 4) } else { (capture.width / 4, capture.width) };
        screen::read_text_in(capture, (left, 0, right, capture.height), 2)
    }

    pub(crate) fn wait_for(&self, test: impl Fn(&str) -> bool, what: &str, name: &str) -> Result<Line> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (capture, lines) = self.read(name)?;
            if let Some(line) = lines.iter().find(|line| test(&line.text)) {
                return Ok(line.clone());
            }
            if let Some(line) = self.read_closely(&capture)?.into_iter().find(|line| test(&line.text)) {
                return Ok(line);
            }
            if Instant::now() > deadline {
                return Err(self.failure(&format!("timed out waiting for {what}"), name, &lines));
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Checks a capture taken after a click, with nothing else sent to the
    /// window, so no hover, focus or later input can produce the frame.
    fn expect(&self, test: impl Fn(&str) -> bool, what: &str, name: &str) -> Result {
        thread::sleep(Duration::from_millis(700));
        let (capture, lines) = self.read(name)?;
        // The same frame enlarged, where small type reads wrong in it whole.
        let shown = |lines: &[Line]| lines.iter().any(|line| test(&line.text));
        if shown(&lines) || shown(&self.read_closely(&capture)?) {
            Ok(())
        } else {
            Err(self.failure(&format!("one click did not render {what}"), name, &lines))
        }
    }

    /// A row of the ProtonnCord sidebar group, read until its position holds
    /// across three captures: selecting a page collapses or expands other
    /// groups with an animation that can start a moment later.
    fn sidebar_row(&self, label: &str) -> Result<Line> {
        let mut positions = Vec::new();
        let mut last = Vec::new();
        for _ in 0..30 {
            let (_, lines) = self.read("sidebar")?;
            let heading = lines.iter().find(|line| loose(&line.text) == "protonncord");
            let logout = lines.iter().find(|line| loose(&line.text).ends_with(&loose("logout")));
            let row = match (heading, logout) {
                // The first such row: Phoenix has a Developer row of its
                // own, under the group's.
                (Some(heading), Some(logout)) if logout.y > heading.y => lines
                    .iter()
                    .filter(|line| {
                        line.y > heading.y
                            && line.y < logout.y
                            && line.x < heading.right + 60
                            // OCR may read the row's icon as leading characters.
                            && (loose(&line.text) == loose(label)
                                || line.text.to_ascii_lowercase().ends_with(&format!(" {}", label.to_ascii_lowercase())))
                    })
                    .min_by_key(|line| line.y)
                    .cloned(),
                (Some(_), Some(_)) => {
                    return Err(self.failure(
                        "Log Out is not below the ProtonnCord group",
                        "sidebar",
                        &lines,
                    ));
                }
                _ => None,
            };
            if row.is_none() {
                // On a short window the group is below the sidebar's fold.
                // The settings sidebar's own search box sits under the
                // profile's "Edit Profiles" link.
                let profile = lines
                    .iter()
                    .find(|line| line.text.eq_ignore_ascii_case("Edit Profiles"));
                let search = profile.and_then(|profile| {
                    lines.iter().find(|line| {
                        shows(&line.text, "Search")
                            && line.y > profile.y
                            && line.y < profile.y + 120
                            && (line.x - profile.x).abs() < 120
                    })
                });
                if let Some(search) = search {
                    screen::scroll(self.window, search.x + 20, search.y + 300, -5);
                    // Let the scroll finish before rows are compared again.
                    thread::sleep(Duration::from_millis(600));
                    positions.clear();
                    continue;
                }
            }
            positions.push(row.as_ref().map(|row| (row.x, row.y)));
            // Reading the same row again may place it a pixel or two off,
            // as OCR takes the picture for a little more or less tilted.
            let near = |position: &Option<(i32, i32)>, row: &Line| {
                position.is_some_and(|(x, y)| (x - row.x).abs() <= 3 && (y - row.y).abs() <= 3)
            };
            if let Some(row) = row
                && positions.len() >= 3
                && positions[positions.len() - 3..].iter().all(|position| near(position, &row))
            {
                return Ok(row);
            }
            last = lines;
            thread::sleep(Duration::from_millis(250));
        }
        Err(self.failure(
            &format!("no settled {label} row under the ProtonnCord heading, last at {:?}", &positions[positions.len().saturating_sub(8)..]),
            "sidebar",
            &last,
        ))
    }

    pub(crate) fn open(&self, label: &str) -> Result {
        let row = self.sidebar_row(label)?;
        if loose(&row.text).contains(&loose("logout")) {
            return Err("refusing to click Log Out".into());
        }
        let (x, y) = row.center();
        screen::click(self.window, x, y);
        Ok(())
    }

    /// The switch on the row titled `title`: drawn in Phoenix's blurple, or
    /// the colour of the theme that is on, when
    /// on, with a white knob when off. It is the first one right of the
    /// title, level with it or its description, so the scan covers a band
    /// from the title down. Other things share that band: a button's
    /// label, and in a grid the next card's title and switch.
    fn switch(&self, title: &str, name: &str) -> Result<(i32, i32, bool)> {
        /// A run of switch-coloured pixels along one row of the capture.
        struct Run {
            first: i32,
            last: i32,
            y: i32,
            hits: i32,
            on: bool,
            blurple: bool,
            /// The white pixels it ends in, and the most it has in a row.
            white: i32,
            knob: i32,
        }
        impl Run {
            fn width(&self) -> i32 {
                self.last - self.first + 1
            }
            /// A knob or a track: no narrower than a knob, no wider than
            /// a switch, and filled, where a word is mostly gaps.
            fn solid(&self) -> bool {
                (12..=64).contains(&self.width()) && self.hits * 100 >= self.width() * 85
            }
            /// A tag or a badge is a strong colour too. Only a switch is
            /// Phoenix's blurple or has a knob, which is wider than a
            /// letter's stroke.
            fn switch(&self) -> bool {
                self.solid() && (self.blurple || self.knob >= 12)
            }
        }
        let (capture, lines) = self.read(name)?;
        // OCR reads a capital as its small letter where the two differ
        // only in size, as in P and C, and a wide gap in a word as a space.
        let line = lines
            .iter()
            .find(|line| loose(&line.text) == loose(title))
            .ok_or_else(|| self.failure(&format!("no {title} row"), name, &lines))?;
        // Posted clicks on the knob itself do not reach the switch, so aim
        // at the track: its middle when on (blurple, or the active theme's
        // colour), and right of the knob when off (only the white knob
        // shows).
        const KNOB_TO_TRACK: i32 = 26;
        // The knob's soft edge inside the track is neither colour.
        const GAP: i32 = 3;
        let mut found: Vec<Run> = Vec::new();
        for y in (line.y..line.bottom + 48).filter(|&y| y < capture.height) {
            let mut open: Option<Run> = None;
            for x in line.right + 60..capture.width - 40 {
                let [r, g, b] = capture.pixel(x, y);
                let knob = r > 225 && g > 225 && b > 225;
                let blurple = b > 200 && r < 140 && g < 150;
                // A theme gives the track of a switch that is on a strong
                // colour of its own.
                let most = r.max(g).max(b);
                let track = blurple || (!knob && most >= 170 && most - r.min(g).min(b) >= 100);
                if !track && !knob {
                    continue;
                }
                match &mut open {
                    Some(run) if x - run.last <= GAP => {
                        run.hits += 1;
                        run.on |= track;
                        run.blurple |= blurple;
                        run.white = if knob && x == run.last + 1 { run.white + 1 } else { i32::from(knob) };
                        run.knob = run.knob.max(run.white);
                        run.last = x;
                    }
                    _ => {
                        found.extend(open.take().filter(Run::switch));
                        open = Some(Run {
                            first: x,
                            last: x,
                            y,
                            hits: 1,
                            on: track,
                            blurple,
                            white: i32::from(knob),
                            knob: i32::from(knob),
                        });
                    }
                }
            }
            found.extend(open.filter(Run::switch));
        }
        // The title's own switch is the nearest, and its widest row crosses
        // its middle.
        let nearest = found.iter().map(|run| run.first).min();
        let best = found
            .iter()
            .filter(|run| nearest.is_some_and(|nearest| run.first - nearest <= 12))
            .max_by_key(|run| run.width());
        match best {
            Some(run) => {
                let middle = (run.first + run.last) / 2 + if run.on { 0 } else { KNOB_TO_TRACK };
                Ok((middle, run.y, run.on))
            }
            None => Err(self.failure(&format!("no switch on the {title} row"), name, &lines)),
        }
    }

    pub(crate) fn toggle(&self, title: &str, name: &str) -> Result {
        let (x, y, _) = self.switch(title, name)?;
        screen::click(self.window, x, y);
        Ok(())
    }

    /// Checks the switch of the row titled `title` is `on`, or off.
    fn switched(&self, title: &str, on: bool, name: &str) -> Result {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match self.switch(title, name) {
                Ok((_, _, shown)) if shown == on => return Ok(()),
                Ok(_) if Instant::now() > deadline => {
                    return Err(format!("{title}'s switch is not {}; see {name}.bmp", if on { "on" } else { "off" }));
                }
                Err(error) if Instant::now() > deadline => return Err(error),
                _ => thread::sleep(Duration::from_millis(300)),
            }
        }
    }

    /// Clicks the words `label`, once they are there: a button.
    pub(crate) fn press(&self, label: &str, name: &str) -> Result {
        let wanted = loose(label);
        let (x, y) = self.wait_for(|text| loose(text) == wanted, &format!("the {label} button"), name)?.center();
        screen::click(self.window, x, y);
        Ok(())
    }

    /// Types `text` into the search field that shows `shown`, its
    /// placeholder or what was typed in it before: a click on it, as many
    /// Backspaces as it holds, then the characters.
    pub(crate) fn search(&self, shown: &str, text: &str, name: &str) -> Result {
        let (x, y) = self.wait_for(|line| shows(line, shown), &format!("the field that shows {shown}"), name)?.center();
        screen::click(self.window, x, y);
        thread::sleep(Duration::from_millis(400));
        if !shown.starts_with("Search") {
            // The click put the caret where it landed in the text.
            screen::press_key(self.window, VK_END, 0x4f);
            screen::press_backspace(self.window, shown.chars().count());
        }
        screen::type_text(self.window, text);
        Ok(())
    }

    /// The text now in the field that showed `was`: the line that starts
    /// where that one did, once it reads something `test` passes. A search
    /// field's line is its text alone, without its magnifier.
    fn field_at(&self, was: &Line, test: impl Fn(&str) -> bool, what: &str, name: &str) -> Result<Line> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (capture, mut lines) = self.read(name)?;
            lines.extend(self.read_closely(&capture)?);
            // The magnifier is read with one line and not with another:
            // the line starts where `was` did, or a magnifier away.
            let found = lines.iter().find(|line| (line.y - was.y).abs() < 12 && (line.x - was.x).abs() < 48 && test(past_icon(&line.text)));
            if let Some(found) = found {
                return Ok(text_of(&capture, found));
            }
            if Instant::now() > deadline {
                return Err(self.failure(&format!("the field does not show {what}"), name, &lines));
            }
            thread::sleep(Duration::from_millis(400));
        }
    }

    /// Waits until no line reads `text`.
    pub(crate) fn gone(&self, text: &str, what: &str, name: &str) -> Result {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (_, lines) = self.read(name)?;
            if !lines.iter().any(|line| line.text == text) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(self.failure(what, name, &lines));
            }
            thread::sleep(Duration::from_millis(400));
        }
    }

    /// Opens the dropdown that shows `dropdown`, whose list is longer than
    /// what is seen of it, and checks the light stays under a mouse that
    /// does not move while the wheel turns the list under it. Told from
    /// the colours alone: one row's height of the list is lit, where the
    /// mouse is, before the wheel turns and after.
    fn wheel_keeps_light(&self, dropdown: &Line, name: &str) -> Result {
        let (x, y) = dropdown.center();
        screen::click(self.window, x, y);
        // The options are under the dropdown, in its column; what the
        // page shows under the list is further apart.
        let options = |lines: &[Line]| {
            let mut options: Vec<Line> =
                lines.iter().filter(|line| line.y > dropdown.bottom + 4 && (line.x - dropdown.x).abs() < 30).cloned().collect();
            options.sort_by_key(|line| line.y);
            if options.len() > 2 {
                let step = options[1].center().1 - options[0].center().1;
                let apart = |pair: &[Line]| {
                    let gap = pair[1].center().1 - pair[0].center().1;
                    gap * 10 > step * 13 || gap * 10 < step * 7
                };
                let end = options.windows(2).position(apart).map_or(options.len(), |at| at + 1);
                options.truncate(end);
            }
            options
        };
        let open = format!("{name}-open");
        let deadline = Instant::now() + Duration::from_secs(20);
        let listed = loop {
            let (_, lines) = self.read(&open)?;
            let listed = options(&lines);
            if listed.len() >= 5 {
                break listed;
            }
            if Instant::now() > deadline {
                return Err(self.failure("the dropdown lists fewer than five options", &open, &lines));
            }
            thread::sleep(Duration::from_millis(400));
        };
        let step = listed[1].center().1 - listed[0].center().1;
        let (top, bottom) = (listed[0].y - 4, listed[listed.len() - 1].bottom + 4);
        // Right of the options' names, where nothing is written.
        let column = dropdown.x + 200;
        let differs = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).map(|(&a, b)| (i32::from(a) - i32::from(b)).abs()).sum::<i32>() > 12;
        let (px, py) = listed[2].center();
        screen::hover(self.window, px, py);
        thread::sleep(Duration::from_millis(700));
        let (held, _) = self.read(&format!("{name}-held"))?;
        let lit = held.pixel(column, py);
        let rest = held.pixel(column, listed[4].center().1);
        let lit_rows = |capture: &Capture| (top..bottom).filter(|&y| !differs(capture.pixel(column, y), lit)).count() as i32;
        let one_row = |rows: i32| rows * 10 >= step * 6 && rows * 10 <= step * 14;
        screen::scroll(self.window, px, py, -1);
        thread::sleep(Duration::from_millis(900));
        let (turned, _) = self.read(&format!("{name}-turned"))?;
        screen::press_escape(self.window);
        thread::sleep(Duration::from_millis(500));
        if !differs(lit, rest) || !one_row(lit_rows(&held)) {
            return Err(format!(
                "the option under the mouse is not the one lit: {lit:?} under it, {rest:?} two below, {} lit rows of pixels where an option is {step} high; see {name}-held.bmp",
                lit_rows(&held)
            ));
        }
        // The names moved: the list did turn.
        let moved = (top..bottom)
            .flat_map(|y| (dropdown.x..dropdown.x + 120).step_by(2).map(move |x| (x, y)))
            .filter(|&(x, y)| differs(held.pixel(x, y), turned.pixel(x, y)))
            .count();
        if moved < 200 {
            return Err(format!("the wheel did not turn the dropdown's list; see {name}-held.bmp and {name}-turned.bmp"));
        }
        if differs(turned.pixel(column, py), lit) || !one_row(lit_rows(&turned)) {
            return Err(format!(
                "the light left the mouse when the wheel turned the list: {:?} under it, where {lit:?} is lit, and {} lit rows of pixels where an option is {step} high; see {name}-turned.bmp",
                turned.pixel(column, py),
                lit_rows(&turned)
            ));
        }
        Ok(())
    }

    /// Opens the dropdown that shows `dropdown` and checks its list marks
    /// the option under the mouse: `first` is lit while the mouse is on
    /// it and `second` is not, and the other way round once it moves.
    /// Leaves the list closed.
    fn hover_lights(&self, dropdown: &Line, first: &str, second: &str, name: &str) -> Result {
        let (x, y) = dropdown.center();
        screen::click(self.window, x, y);
        let find = |lines: &[Line], text: &str| {
            lines
                .iter()
                .filter(|line| line.y > dropdown.bottom && loose(&line.text) == loose(text))
                .min_by_key(|line| line.y)
                .cloned()
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let (one, two) = loop {
            let (_, lines) = self.read(&format!("{name}-open"))?;
            if let (Some(one), Some(two)) = (find(&lines, first), find(&lines, second)) {
                break (one, two);
            }
            if Instant::now() > deadline {
                return Err(self.failure(&format!("the dropdown does not list {first} and {second}"), &format!("{name}-open"), &lines));
            }
            thread::sleep(Duration::from_millis(400));
        };
        // A point of each option's row over the start of its name, where
        // nothing is written: a short list is hardly wider than its names.
        let beside = |line: &Line| (line.x + 2, line.y - 7);
        let colours = |capture: &Capture| (capture.pixel(beside(&one).0, beside(&one).1), capture.pixel(beside(&two).0, beside(&two).1));
        let differs = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).map(|(&a, b)| (i32::from(a) - i32::from(b)).abs()).sum::<i32>() > 12;
        let over = |line: &Line, name: &str| -> Result<([u8; 3], [u8; 3])> {
            let (x, y) = line.center();
            screen::hover(self.window, x, y);
            thread::sleep(Duration::from_millis(700));
            Ok(colours(&self.read(name)?.0))
        };
        let (lit_one, rest_two) = over(&one, &format!("{name}-first"))?;
        let (rest_one, lit_two) = over(&two, &format!("{name}-second"))?;
        screen::press_escape(self.window);
        thread::sleep(Duration::from_millis(500));
        if !differs(lit_one, rest_one) || !differs(lit_two, rest_two) {
            return Err(format!(
                "the option under the mouse is not lit: {first} is {lit_one:?} under it and {rest_one:?} beside it, {second} {lit_two:?} and {rest_two:?}; see {name}-first.bmp and {name}-second.bmp"
            ));
        }
        if differs(rest_one, rest_two) {
            return Err(format!("two options that are not under the mouse differ: {rest_one:?} and {rest_two:?}; see {name}-second.bmp"));
        }
        Ok(())
    }

    /// Scrolls the page until a line reads `title` clear of its edges:
    /// down the page, or back up it. A page of rows may be longer than
    /// the window.
    pub(crate) fn scroll_to(&self, title: &str, down: bool, name: &str) -> Result<Line> {
        let mut last = Vec::new();
        for _ in 0..24 {
            // Read again enlarged: a short title, such as "Back", is lost
            // in the reading of the whole window now and then.
            let (capture, mut lines) = self.read(name)?;
            lines.extend(self.read_closely(&capture)?);
            let found = lines
                .iter()
                .find(|line| loose(&line.text) == loose(title) && line.y > 120 && line.bottom < capture.height - 90);
            if let Some(line) = found {
                return Ok(line.clone());
            }
            // Over the page, right of the settings sidebar: the mouse is
            // there when its wheel turns, and Phoenix scrolls what it
            // believes the mouse is over.
            let (x, y) = (capture.width / 2 + 100, capture.height / 2);
            screen::hover(self.window, x, y);
            thread::sleep(Duration::from_millis(150));
            screen::scroll(self.window, x, y, if down { -3 } else { 3 });
            thread::sleep(Duration::from_millis(700));
            last = lines;
        }
        Err(self.failure(&format!("scrolling the page did not bring up {title}"), name, &last))
    }

    /// Leaves a plugin's page or a theme's by the arrow before its title, at
    /// the page's top: scrolled back to, where the page was scrolled down.
    pub(crate) fn back(&self, name: &str) -> Result {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut last = None;
        loop {
            let capture = screen::capture(self.window)?;
            let (x, y) = (capture.width / 2 + 100, capture.height / 2);
            screen::hover(self.window, x, y);
            thread::sleep(Duration::from_millis(150));
            screen::scroll(self.window, x, y, 60);
            thread::sleep(Duration::from_millis(700));
            let (capture, lines) = self.read(name)?;
            // The title is the first line of the page with an icon close
            // before it, at the page's left edge. The chat behind the page
            // is read as well, right of it.
            let edge = lines.iter().filter(|line| line.y < 100).find(|line| loose(&line.text) == "protonncord").map(|line| line.x);
            let inked = |line: &Line| {
                let ground = capture.pixel(line.x - 4, line.center().1);
                let differs = |x: i32, y: i32| capture.pixel(x, y).iter().zip(ground).map(|(&a, b)| (i32::from(a) - i32::from(b)).abs()).sum::<i32>() > 60;
                (line.x - 36..line.x - 8).any(|x| (line.y..line.bottom).any(|y| differs(x, y)))
            };
            let title = edge.and_then(|edge| {
                lines.iter().filter(|line| line.y > 120 && line.y < 420 && (edge + 40..edge + 420).contains(&line.x) && inked(line)).min_by_key(|line| line.y)
            });
            // Once the page has come to rest there.
            let at = title.map(|title| (title.x - 24, title.center().1));
            if let Some((x, y)) = at.filter(|_| at == last) {
                screen::click(self.window, x, y);
                return Ok(());
            }
            last = at;
            if Instant::now() > deadline {
                return Err(self.failure("no way back at the page's top", name, &lines));
            }
        }
    }

    /// What stands at the end of the row titled `title`, the first of
    /// that title down the page: the words in its text field or on its
    /// dropdown, right of the title and level with the row.
    pub(crate) fn beside(&self, title: &str, name: &str) -> Result<Line> {
        /// As wide as a page's rows are.
        const ROW: i32 = 700;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (capture, lines) = self.read(name)?;
            let titled = |lines: &[Line]| lines.iter().filter(|line| loose(&line.text) == loose(title)).min_by_key(|line| line.y).cloned();
            let read = titled(&lines);
            let level = |line: &&Line, row: &Line| {
                let middle = line.center().1;
                line.x > row.right + 40 && line.x < row.x + ROW && middle > row.y - 12 && middle < row.bottom + 36
            };
            // Read again enlarged where the title or what is beside it is
            // missing: a short word is lost now and then.
            let closely = match &read {
                Some(row) if lines.iter().any(|line| level(&line, row)) => Vec::new(),
                _ => self.read_closely(&capture)?,
            };
            let row = read.or_else(|| titled(&closely));
            let control = row.as_ref().and_then(|row| {
                lines
                    .iter()
                    .chain(&closely)
                    .filter(|line| level(line, row))
                    // The nearest: a menu has the conversation behind it,
                    // further right on the same line.
                    .min_by_key(|line| line.x)
            });
            if let Some(control) = control {
                return Ok(control.clone());
            }
            if Instant::now() > deadline {
                return Err(self.failure(&format!("nothing to set on the {title} row"), name, &lines));
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Types `text` in the text field of the row titled `title`, in place
    /// of what it holds, and leaves the field with Enter, which sends it
    /// to the plugin.
    pub(crate) fn type_beside(&self, title: &str, text: &str, name: &str) -> Result {
        self.type_parts_beside(title, &[text], name)
    }

    /// As [`Ui::type_beside`], with a second and a half between the `parts`.
    fn type_parts_beside(&self, title: &str, parts: &[&str], name: &str) -> Result {
        self.type_parts(&self.beside(title, name)?, parts);
        Ok(())
    }

    /// Types `parts` in place of what `field` reads.
    pub(crate) fn type_parts(&self, field: &Line, parts: &[&str]) {
        let (x, y) = field.center();
        screen::click(self.window, x, y);
        thread::sleep(Duration::from_millis(400));
        // A placeholder is not text: an empty field has nothing to erase.
        if !matches!(field.text.as_str(), "Type here" | "Paste it here") {
            // The click put the caret where it landed in the text. A long
            // text shows only its start, so more is erased than is read.
            screen::press_key(self.window, VK_END, 0x4f);
            screen::press_backspace(self.window, field.text.chars().count() + 80);
        }
        for (at, part) in parts.iter().enumerate() {
            if at > 0 {
                thread::sleep(Duration::from_millis(1500));
            }
            screen::type_text(self.window, part);
        }
        thread::sleep(Duration::from_millis(300));
        screen::press_enter(self.window);
    }

    /// Chooses `option` in the dropdown of the row titled `title`: opens
    /// its list, types `typed` in the search field a long list has, and
    /// clicks the option, which is under the dropdown.
    pub(crate) fn choose(&self, title: &str, typed: &str, option: &str, name: &str) -> Result {
        let dropdown = self.beside(title, name)?;
        self.choose_from(&dropdown, title, typed, option, name)
    }

    /// The line reading `text` where `was` stood: a dropdown's label once
    /// another of its options is chosen.
    fn label_at(&self, was: &Line, text: &str, name: &str) -> Result<Line> {
        // A dropdown with a search that has the keyboard has a caret after
        // its option, which blinks: it may be read as one more letter, or
        // as part of the last one, and is not there in the next reading.
        let shows = |line: &Line| {
            let (read, wanted) = (loose(&line.text), loose(text));
            read == wanted || (read.starts_with(&wanted) && read.len() == wanted.len() + 1)
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let (capture, lines) = self.read(name)?;
            let there = |line: &&Line| shows(line) && (line.y - was.y).abs() < 12 && (line.x - was.x).abs() < 12;
            if let Some(found) = lines.iter().find(there) {
                return Ok(found.clone());
            }
            if let Some(found) = self.read_closely(&capture)?.iter().find(there) {
                return Ok(found.clone());
            }
            if Instant::now() > deadline {
                return Err(self.failure(&format!("the dropdown does not show {text}"), name, &lines));
            }
            thread::sleep(Duration::from_millis(300));
        }
    }

    /// Chooses `option` in the dropdown that shows `dropdown`.
    fn choose_from(&self, dropdown: &Line, title: &str, typed: &str, option: &str, name: &str) -> Result {
        let (x, y) = dropdown.center();
        screen::click(self.window, x, y);
        thread::sleep(Duration::from_millis(500));
        if !typed.is_empty() {
            // The keys of a keyboard, as a dropdown with a search is typed
            // in: it starts over at the first key pressed in it.
            screen::type_keys(self.window, typed);
            thread::sleep(Duration::from_millis(500));
        }
        let open = format!("{name}-open");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            // Read again enlarged: a short option, such as "OpenAI", loses
            // a letter in the reading of the whole window now and then.
            let (capture, mut lines) = self.read(&open)?;
            lines.extend(self.read_closely(&capture)?);
            // A tile title alongside the open menu can be read as part
            // of an option. Read the dropdown column separately as well.
            if !lines.iter().any(|line| loose(&line.text) == loose(option)) {
                let area = (dropdown.x - 8, dropdown.bottom, dropdown.x + 145, dropdown.bottom + 260);
                lines.extend(screen::read_text_in(&capture, area, 2)?);
            }
            let options = || lines.iter().filter(|line| line.right > dropdown.x - 260 && loose(&line.text) == loose(option));
            // Under its button, or over it where there is no room under.
            let listed = options()
                .filter(|line| line.y > dropdown.bottom)
                .min_by_key(|line| line.y)
                .or_else(|| options().filter(|line| line.bottom < dropdown.y && dropdown.y - line.bottom < 420).max_by_key(|line| line.y));
            if let Some(listed) = listed {
                let (x, y) = listed.center();
                screen::click(self.window, x, y);
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(self.failure(&format!("the {title} dropdown does not list {option}"), &open, &lines));
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Opens the page of the plugin titled `title` by a press on its tile.
    fn plugin_settings(&self, title: &str, name: &str) -> Result {
        let found = self.wait_for(|text| loose(text) == loose(title), &format!("{title} on the Plugins page"), name)?;
        // The tiles may still move as the page opens: where it holds.
        thread::sleep(Duration::from_millis(400));
        let (capture, mut lines) = self.read(name)?;
        lines.extend(self.read_closely(&capture)?);
        let now = lines.iter().filter(|line| loose(&line.text) == loose(title)).min_by_key(|line| line.y).cloned();
        let (x, y) = now.unwrap_or(found).center();
        screen::click(self.window, x, y);
        Ok(())
    }

    /// The middle of the gear on the tile of the plugin titled `title`, two
    /// to a row, if it has one.
    fn gear_on(&self, name: &str, title: &str) -> Result<Option<(i32, i32)>> {
        /// From where a tile's name starts to the middle of its gear, and
        /// half of the gear.
        const GEAR: i32 = 243;
        const HALF: i32 = 9;
        let found = self.wait_for(|text| loose(text) == loose(title), &format!("{title} on the Plugins page"), name)?;
        let capture = screen::capture(self.window)?;
        let (x, y) = (found.x + GEAR, found.center().1);
        let ground = capture.pixel(x - 2 * HALF, y);
        let inked = (x - HALF..x + HALF)
            .flat_map(|x| (y - HALF..y + HALF).map(move |y| (x, y)))
            .filter(|&(x, y)| capture.pixel(x, y).iter().zip(ground).map(|(&a, b)| (i32::from(a) - i32::from(b)).abs()).sum::<i32>() > 60)
            .count();
        Ok((inked > 30).then_some((x, y)))
    }

    /// The middle of an icon at the end of the row that has the page's title
    /// `title`: the last one for 0, the one before it for 1.
    fn icon_at_end(&self, title: &str, from_end: i32, name: &str) -> Result<(i32, i32)> {
        /// How wide a page is, an icon's button, and what is between two.
        const PAGE: i32 = 696;
        const BUTTON: i32 = 32;
        const GAP: i32 = 4;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (_, lines) = self.read(name)?;
            // Not the sidebar's row of the same name, which is further down.
            let found = lines.iter().filter(|line| loose(&line.text) == loose(title) && line.y < 420).max_by_key(|line| line.x);
            if let Some(found) = found {
                return Ok((found.x + PAGE - BUTTON / 2 - from_end * (BUTTON + GAP), found.center().1));
            }
            if Instant::now() > deadline {
                return Err(self.failure(&format!("no page titled {title}"), name, &lines));
            }
            thread::sleep(Duration::from_millis(400));
        }
    }

    /// Opens the editor of the theme named `theme` by the pencil on its card.
    pub(crate) fn edit_theme(&self, theme: &str, name: &str) -> Result {
        /// From where a card's name starts to the middle of its pencil.
        const PENCIL: i32 = 342 - 2 * 10 - 16;
        let title = self.wait_for(|text| loose(text) == loose(theme), &format!("{theme}'s card"), name)?;
        screen::click(self.window, title.x + PENCIL, title.center().1);
        Ok(())
    }

    /// Opens User Settings by clicking the gear in the user panel, at the
    /// window's bottom left.
    /// Waits for User Settings to show the ProtonnCord group of its
    /// sidebar, scrolling the sidebar down to it in a window too short to
    /// show it at once. `name` names the capture.
    pub(crate) fn group_in_view(&self, name: &str) -> Result {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, lines) = self.read(name)?;
            if lines.iter().any(|line| line.text == "ProtonnCord") {
                return Ok(());
            }
            // The sidebar's own search box, under the profile's link.
            let profile = lines.iter().find(|line| line.text.eq_ignore_ascii_case("Edit Profiles"));
            let search = profile.and_then(|profile| {
                lines.iter().find(|line| {
                    shows(&line.text, "Search") && line.y > profile.y && line.y < profile.y + 120 && (line.x - profile.x).abs() < 120
                })
            });
            if let Some(search) = search {
                // To the sidebar's end: the group is the last but Log Out.
                screen::scroll(self.window, search.x + 20, search.y + 300, -40);
            }
            if Instant::now() > deadline {
                return Err(self.failure("timed out waiting for the ProtonnCord heading", name, &lines));
            }
            thread::sleep(Duration::from_millis(700));
        }
    }

    pub(crate) fn open_settings(&self) -> Result {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            screen::send_to_back(self.window);
            let capture = screen::capture(self.window)?;
            if let Some((x, y)) = find_gear(&capture) {
                screen::click(self.window, x, y);
                // A Phoenix that has just drawn may not take the click yet:
                // the gear is still there then, and settings would cover it.
                for _ in 0..3 {
                    thread::sleep(Duration::from_secs(3));
                    match find_gear(&screen::capture(self.window)?) {
                        Some((x, y)) => screen::click(self.window, x, y),
                        None => break,
                    }
                }
                return Ok(());
            }
            if Instant::now() > deadline {
                capture.save(&self.captures.join("startup.bmp"));
                return Err(format!(
                    "cannot find the User Settings gear. Capture: {}",
                    self.captures.join("startup.bmp").display()
                ));
            }
            thread::sleep(Duration::from_secs(1));
        }
    }
}

/// A line as OCR may as well have read it: it takes a capital for its small
/// letter where the two differ only in size, and drops or adds spaces.
/// Text as compared with what OCR reads: no spaces, any case, and an l the
/// same as an I, which OCR mixes up in small type ("OpenAl").
pub(crate) fn loose(text: &str) -> String {
    text.chars()
        .filter(|letter| !letter.is_whitespace())
        .map(|letter| match letter.to_ascii_lowercase() {
            'l' => 'i',
            letter => letter,
        })
        .collect()
}

/// The centre of the best match for the gear, if it is close enough. Only
/// the bottom-left of the window, where the user panel is, is searched.
fn find_gear(capture: &Capture) -> Option<(i32, i32)> {
    let gear = |x: i32, y: i32| {
        let at = ((y * GEAR_SIZE + x) * 4) as usize;
        [GEAR[at + 2], GEAR[at + 1], GEAR[at]]
    };
    let mut best = (u64::MAX, 0, 0);
    let width = capture.width.min(500) - GEAR_SIZE;
    for top in (capture.height - 220).max(0)..capture.height - GEAR_SIZE {
        for left in 0..width {
            let mut total = 0u64;
            'pixels: for y in 0..GEAR_SIZE {
                for x in 0..GEAR_SIZE {
                    let (a, b) = (capture.pixel(left + x, top + y), gear(x, y));
                    total += (0..3).map(|c| a[c].abs_diff(b[c]) as u64).sum::<u64>();
                    if total >= best.0 {
                        break 'pixels;
                    }
                }
            }
            if total < best.0 {
                best = (total, left, top);
            }
        }
    }
    let mean = best.0 / (GEAR_SIZE * GEAR_SIZE * 3) as u64;
    if mean <= 12 {
        return Some((best.1 + GEAR_SIZE / 2, best.2 + GEAR_SIZE / 2));
    }
    find_gear_shape(capture)
}

/// The gear by its shape alone, light on dark whatever the colours: a theme
/// paints the account panel under it in its own colour. Each patch is
/// compared in grey, less its own mean, with the gear's.
fn find_gear_shape(capture: &Capture) -> Option<(i32, i32)> {
    let size = GEAR_SIZE as usize;
    let grey = |[red, green, blue]: [u8; 3]| (i32::from(red) * 3 + i32::from(green) * 6 + i32::from(blue)) / 10;
    let gear: Vec<i32> = (0..size * size)
        .map(|at| grey([GEAR[at * 4 + 2], GEAR[at * 4 + 1], GEAR[at * 4]]))
        .collect();
    let gear_mean = gear.iter().sum::<i32>() / gear.len() as i32;
    let gear: Vec<i32> = gear.iter().map(|value| value - gear_mean).collect();
    let (left0, top0) = (0, (capture.height - 220).max(0));
    let (width, height) = (capture.width.min(500), capture.height - top0);
    // A summed-area table of the region's grey, for each patch's mean.
    let pixels: Vec<i32> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| grey(capture.pixel(left0 + x, top0 + y)))
        .collect();
    let (w, h) = (width as usize, height as usize);
    let mut sums = vec![0i64; (w + 1) * (h + 1)];
    for y in 0..h {
        for x in 0..w {
            sums[(y + 1) * (w + 1) + x + 1] =
                i64::from(pixels[y * w + x]) + sums[y * (w + 1) + x + 1] + sums[(y + 1) * (w + 1) + x] - sums[y * (w + 1) + x];
        }
    }
    let mut best = (i64::MAX, 0, 0);
    for top in 0..h.saturating_sub(size) {
        for left in 0..w.saturating_sub(size) {
            let total = sums[(top + size) * (w + 1) + left + size] - sums[top * (w + 1) + left + size]
                - sums[(top + size) * (w + 1) + left]
                + sums[top * (w + 1) + left];
            let mean = (total / (size * size) as i64) as i32;
            let mut difference = 0i64;
            'pixels: for y in 0..size {
                for x in 0..size {
                    difference += i64::from((pixels[(top + y) * w + left + x] - mean - gear[y * size + x]).abs());
                    if difference >= best.0 {
                        break 'pixels;
                    }
                }
            }
            if difference < best.0 {
                best = (difference, left, top);
            }
        }
    }
    let mean = best.0 / (size * size) as i64;
    (mean <= 14).then_some((best.1 as i32 + GEAR_SIZE / 2, top0 + best.2 as i32 + GEAR_SIZE / 2))
}

pub fn run() -> Result {
    files::build()?;
    let home = files::test_home("e2e")?;
    let plugin = phoenix::install_diagnostics(&home)?;
    let example = files::root().join("themes").join("midnight-orchid");
    let installed = home.join("themes").join("midnight-orchid");
    fs::create_dir_all(&installed).map_err(|error| error.to_string())?;
    fs::copy(example.join("theme.json"), installed.join("theme.json"))
        .map_err(|error| error.to_string())?;
    // This test exercises live palette switching within a theme-enabled session.
    fs::write(home.join("themes/.active"), "midnight-orchid").map_err(|error| error.to_string())?;
    let phoenix = Phoenix::launch(&home, &[])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let ui = Ui {
        window,
        captures: home.join("captures"),
        phoenix: &phoenix,
    };

    ui.open_settings()?;
    ui.group_in_view("settings")?;
    ui.sidebar_row("Themes")?;
    println!("Sidebar shows the ProtonnCord heading with Plugins and Themes, above Log Out.");

    ui.open("Plugins")?;
    ui.expect(plugins_page, "the Plugins page", "plugins")?;
    println!("One click on Plugins rendered the Plugins page.");
    let themes_page = |text: &str| loose(text) == loose("New theme");
    let active = home.join("themes").join(".active");
    let chosen = |id: Option<&str>| -> Result {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let saved = fs::read_to_string(&active).ok();
            if saved.as_deref().map(str::trim) == id {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("the theme chosen is {saved:?}, not {id:?}"));
            }
            thread::sleep(Duration::from_millis(100));
        }
    };
    ui.open("Themes")?;
    ui.expect(themes_page, "the Themes page", "themes")?;
    ui.press("Discord", "theme-initial-off")?;
    chosen(None)?;
    println!("One click on Themes rendered the Themes page, and one on Discord's card gave its own colours back.");
    ui.open("Plugins")?;
    ui.expect(plugins_page, "the Plugins page again", "plugins-again")?;
    println!("Switching back to Plugins rendered immediately.");

    // Close settings via its X button, reopen settings, and verify one click
    // on Plugins STILL renders immediately on the very first click.
    let (settings_cap, _) = ui.read("before-reopen")?;
    screen::click(ui.window, settings_cap.width - 32, 64);
    thread::sleep(Duration::from_millis(800));
    ui.open_settings()?;
    ui.group_in_view("settings-reopened")?;
    ui.open("Plugins")?;
    ui.expect(plugins_page, "the Plugins page on first click after reopening settings", "plugins-reopened")?;
    println!("Closing and reopening settings still rendered Plugins on one click.");

    let title = "ProtonCord Diagnostics";
    ui.toggle(title, "toggle")?;
    ui.switched(title, false, "disabled")?;
    ui.phoenix.wait_for_log(
        "[protoncord.diagnostics] unloaded",
        1,
        Duration::from_secs(15),
    )?;
    // Its page is the same while it is off: the settings it last had, with
    // switches that can be changed. A button needs the plugin and is left
    // out. What is switched now, the plugin is told when it next starts.
    ui.plugin_settings(title, "settings-off")?;
    ui.wait_for(|text| text == "Example switch", "the plugin's settings while it is off", "settings-off")?;
    let (_, lines) = ui.read("settings-off")?;
    if lines.iter().any(|line| loose(&line.text) == "runchecks") {
        return Err(ui.failure("a plugin that is off still shows a button only it can answer", "settings-off", &lines));
    }
    ui.toggle("Example switch", "settings-off")?;
    thread::sleep(Duration::from_millis(700));
    ui.read("settings-switched")?;
    if ui.phoenix.log().contains("settings: example switched") {
        return Err("a plugin that is off was told of a switch".into());
    }
    ui.back("settings-switched")?;
    ui.expect(plugins_page, "the Plugins page again", "back-from-settings")?;
    ui.switched(title, false, "back-from-settings")?;
    ui.toggle(title, "toggle-off")?;
    ui.switched(title, true, "enabled")?;
    ui.phoenix.wait_for_log(
        "[protoncord.diagnostics] active",
        2,
        Duration::from_secs(15),
    )?;
    ui.phoenix.wait_for_log(
        "[protoncord.diagnostics] settings: example switched on",
        1,
        Duration::from_secs(15),
    )?;
    println!("The plugin switch unloaded and reloaded the plugin live, with one click each.");
    println!("Its settings stayed on its page while it was off, and a switch changed then reached it when it started.");

    // The Developer page: what was found in this Phoenix, and the host's
    // own checks of what it gives plugins.
    ui.open("Diagnostics")?;
    ui.expect(|text| loose(text) == loose("Phoenix compatibility"), "the Developer page", "developer")?;
    let (_, lines) = ui.read("developer")?;
    if lines.iter().any(|line| loose(&line.text) == loose("unavailable")) {
        return Err(ui.failure("the Developer page reports a hook that is not installed", "developer", &lines));
    }
    ui.press("Run checks", "developer")?;
    ui.wait_for(|text| text == "Plugin sandbox", "what the checks found", "developer-checked")?;
    let (_, lines) = ui.read("developer-checked")?;
    let passed = lines.iter().filter(|line| loose(&line.text) == "passed").count();
    if passed != 3 || lines.iter().any(|line| loose(&line.text) == loose("failed")) {
        return Err(ui.failure(&format!("{passed} of the 3 runtime checks passed"), "developer-checked", &lines));
    }
    for check in ["Plugin storage", "Windows encryption", "Plugin sandbox"] {
        if !ui.phoenix.log().contains(&format!("[developer] {check}: ")) {
            return Err(format!("the log does not say what became of the {check} check"));
        }
    }
    println!("The Developer page listed every hook as installed, and its three runtime checks passed.");
    ui.open("Plugins")?;
    ui.expect(plugins_page, "the Plugins page after the Developer page", "plugins-after-developer")?;

    ui.open("Themes")?;
    ui.expect(themes_page, "the Themes page", "themes-for-switch")?;
    let (before_theme, _) = ui.read("themes-before-color")?;
    let sample = (before_theme.width / 2, before_theme.height * 2 / 3);
    let original_bg = before_theme.pixel(sample.0, sample.1);

    ui.press("Midnight Orchid", "theme-on")?;
    chosen(Some("midnight-orchid"))?;
    thread::sleep(Duration::from_millis(700));
    let (active_cap, _) = ui.read("theme-active-color")?;
    let active_bg = active_cap.pixel(sample.0, sample.1);
    if active_bg == original_bg {
        return Err(format!(
            "turning Midnight Orchid on did not recolour Phoenix (still {active_bg:?})"
        ));
    }

    // A second press on the card of the theme that is on leaves it on.
    ui.press("Midnight Orchid", "theme-again")?;
    thread::sleep(Duration::from_millis(500));
    chosen(Some("midnight-orchid"))?;
    ui.press("Discord", "theme-off")?;
    chosen(None)?;
    thread::sleep(Duration::from_millis(700));
    let (off_cap, _) = ui.read("theme-off-color")?;
    let reverted_bg = off_cap.pixel(sample.0, sample.1);
    if reverted_bg != original_bg {
        return Err(format!(
            "turning Midnight Orchid off did not restore Discord's colours (expected {original_bg:?}, got {reverted_bg:?})"
        ));
    }
    println!(
        "The theme's card recoloured Phoenix live ({original_bg:?} -> {active_bg:?}) and restored Discord's colours ({reverted_bg:?})."
    );

    // Folders dropped in while Phoenix runs. The plugin arrives switched on
    // and asking for the network. Nobody here approved that, so it does not
    // run and its switch shows off. The switch only shows what it asks for;
    // "Turn on", in the switch's place there, approves it. Its DLL belongs to
    // another plugin, so it is then found and refused.
    let dropped_theme = home.join("themes").join("Dropped Theme");
    fs::create_dir_all(&dropped_theme).map_err(|error| error.to_string())?;
    fs::write(
        dropped_theme.join("theme.json"),
        r#"{ "name": "Dropped Theme Example" }"#,
    )
    .map_err(|error| error.to_string())?;
    let dropped_plugin = home.join("plugins").join("Dropped Plugin");
    fs::create_dir_all(&dropped_plugin).map_err(|error| error.to_string())?;
    let manifest =
        fs::read_to_string(plugin.join("plugin.json")).map_err(|error| error.to_string())?;
    let mut manifest: serde_json::Value =
        serde_json::from_str(&manifest).map_err(|error| error.to_string())?;
    manifest["id"] = "example.dropped".into();
    manifest["name"] = "Dropped Example".into();
    manifest["enabled"] = true.into();
    manifest["min_abi_minor"] = 6.into();
    manifest["capabilities"]
        .as_array_mut()
        .ok_or("the diagnostics manifest lists no capabilities")?
        .push("net".into());
    manifest["permissions"] = serde_json::json!({ "net": ["example.com"] });
    fs::copy(
        plugin.join("protoncord_diagnostics.dll"),
        dropped_plugin.join("protoncord_diagnostics.dll"),
    )
    .map_err(|error| error.to_string())?;
    fs::write(dropped_plugin.join("plugin.json"), manifest.to_string()).map_err(|error| error.to_string())?;
    ui.open("Themes")?;
    ui.expect(
        |text| text == "Dropped Theme Example",
        "the dropped theme",
        "dropped-theme",
    )?;
    broken_themes(&ui, &home.join("themes"))?;
    ui.open("Plugins")?;
    ui.expect(
        |text| text == "Dropped Example",
        "the dropped plugin",
        "dropped-plugin",
    )?;
    ui.expect(
        |text| loose(text).contains(&loose("needsapproval")),
        "that the dropped plugin waits for approval",
        "dropped-asks",
    )?;
    ui.switched("Dropped Example", false, "dropped-off")?;
    let approvals = home.join("data").join("protoncord-host").join("permissions.json");
    let listed = |under: &str| {
        fs::read_to_string(&approvals)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some_and(|all| all[under]["example.dropped"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| entry == "net:example.com")
            }))
    };
    let approved = || listed("plugins");
    if approved() || ui.phoenix.log().contains("[example.dropped]") {
        return Err("a plugin dropped in switched on ran without being approved".into());
    }
    ui.toggle("Dropped Example", "dropped-switch")?;
    ui.wait_for(|text| loose(text) == "turnon", "what the dropped plugin asks for", "dropped-review")?;
    ui.expect(|text| text == "example.com", "the site the dropped plugin asks for", "dropped-review")?;
    if approved() || ui.phoenix.log().contains("[example.dropped]") {
        return Err("the dropped plugin's switch approved it before what it asks for was allowed".into());
    }
    ui.press("Turn on", "dropped-allow")?;
    ui.phoenix
        .wait_for_log("[example.dropped]", 1, Duration::from_secs(15))?;
    ui.wait_for(
        |text| text.contains("does not match"),
        "the dropped plugin's error",
        "dropped-error",
    )?;
    if !approved() {
        return Err("allowing the dropped plugin did not record what was approved".into());
    }
    println!("A plugin dropped in switched on waited: its switch showed what it asks for, and allowing that approved it.");
    // Turned on, its page is its own, where each permission has a switch.
    // With nothing to set, the list of them is open.
    ui.toggle("Connect to 1 site", "dropped-permission")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while approved() || !listed("denied") {
        if Instant::now() > deadline {
            ui.read("dropped-permission-off")?;
            return Err("switching Internet off did not take it from the dropped plugin".into());
        }
        thread::sleep(Duration::from_millis(100));
    }
    ui.read("dropped-permission-off")?;
    println!("Switching one permission off on a plugin's page took it away, and nothing else.");
    println!("Plugin and theme folders dropped in while Phoenix ran appeared on their pages.");
    Ok(())
}

/// Theme files that cannot be used, dropped in while the Themes page is
/// open: each is listed with why, the page and Phoenix carry on, and one
/// whose image is damaged applies without it and says so once chosen.
fn broken_themes(ui: &Ui, themes: &std::path::Path) -> Result {
    let write = |folder: &str, file: &str, bytes: &[u8]| -> Result {
        let folder = themes.join(folder);
        fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        fs::write(folder.join(file), bytes).map_err(|error| error.to_string())
    };
    write("unclosed", "theme.json", br##"{ "name": "Unclosed", "colors": { "text-default": "#fff" "##)?;
    write("nameless", "theme.json", br##"{ "colors": { "text-default": "#ffffff" } }"##)?;
    write("wrong-colour", "theme.json", br##"{ "name": "Wrong Colour", "colors": { "text-default": "white" } }"##)?;
    write("web-theme", "Web.theme.css", b":root { --background-primary: #000; }")?;
    write("damaged", "theme.json", br#"{ "name": "Damaged Image", "background": { "image": "sky.png" } }"#)?;
    write("damaged", "sky.png", b"\x89PNG\r\n\x1a\nthis is not an image")?;
    for (what, name, test) in [
        ("JSON that ends too early", "broken-unclosed", (|text: &str| loose(text).contains("endstoo")) as fn(&str) -> bool),
        // "theme.json has no name" wraps before "name" in a narrow column.
        ("a theme without a name", "broken-nameless", |text: &str| loose(text).contains("hasno")),
        ("a colour that is not one", "broken-colour", |text: &str| loose(text).contains("isnota")),
        ("a CSS theme", "broken-css", |text: &str| loose(text).contains("thisisacsstheme")),
    ] {
        ui.wait_for(test, what, name)?;
    }
    println!("Theme folders that cannot be used are listed with why: bad JSON, no name, a wrong colour, a CSS theme.");
    ui.press("Damaged Image", "broken-damaged")?;
    ui.wait_for(|text| loose(text).contains(&loose("nobackground")), "the damaged image's error", "broken-damaged-on")?;
    ui.phoenix.wait_for_log("could not load", 1, Duration::from_secs(10))?;
    ui.press("Discord", "broken-damaged-off")?;
    println!("A theme whose image is damaged applies without it, and its card says why.");
    for folder in ["unclosed", "nameless", "wrong-colour", "web-theme", "damaged"] {
        fs::remove_dir_all(themes.join(folder)).map_err(|error| error.to_string())?;
    }
    ui.wait_for(|text| text == "Dropped Theme Example", "the Themes page without them", "broken-gone")?;
    let (_, lines) = ui.read("broken-gone")?;
    if lines.iter().any(|line| line.text == "Unclosed" || line.text == "Damaged Image") {
        return Err(ui.failure("themes taken out of the folder stayed on the page", "broken-gone", &lines));
    }
    Ok(())
}

/// Whether a line is one the Plugins page alone has: its search with nothing
/// in it, or the category beside it.
pub(crate) fn plugins_page(text: &str) -> bool {
    shows(text, "Search plugins") || loose(text).starts_with(&loose("All categories")) || text == "None installed"
}

/// `shots`: captures the ProtonnCord settings pages for looking at, with
/// every bundled plugin installed (Translate switched on, Secure Messaging
/// not yet approved), the bundled themes, one whose background image is
/// missing and one with no colours, then Phoenix itself in the theme with
/// a picture.
/// Little is checked beyond each page appearing: only that a plugin's page
/// keeps its settings while a change to what it is allowed restarts it.
pub fn shots() -> Result {
    files::build()?;
    let home = files::test_home("shots")?;
    let plugins = files::root().join("native").join("plugins");
    for entry in fs::read_dir(&plugins).map_err(|error| error.to_string())?.flatten() {
        if entry.path().join("plugin.json").is_file() {
            let plugin = crate::install::install_plugin(&entry.path(), &home.join("plugins"))?;
            // Translate only acts on a right-click, and has the fullest page.
            phoenix::set_enabled(&plugin, entry.file_name() == "translate")?;
        }
    }
    let themes = home.join("themes");
    for name in ["aurora", "christmas-cat", "midnight-orchid"] {
        let installed = themes.join(name);
        fs::create_dir_all(&installed).map_err(|error| error.to_string())?;
        for file in crate::install::theme_files(&files::root().join("themes").join(name))? {
            fs::copy(&file, installed.join(file.file_name().expect("a file"))).map_err(|error| error.to_string())?;
        }
    }
    for (name, manifest) in [
        (
            "sunset",
            r##"{ "name": "Sunset", "description": "A background image behind the default colours.", "colors": { "background-base-lowest": "#2a1020", "background-base-low": "#3a1830", "background-brand": "#ff7a59", "text-default": "#ffe9df" }, "background": { "image": "missing.png" } }"##,
        ),
        ("plain", r##"{ "name": "No Colours" }"##),
        ("unclosed", r##"{ "name": "Unclosed", "colors": { "text-default": "#fff" "##),
        ("typo", r##"{ "name": "Typo", "description": "A colour Phoenix does not have.", "colors": { "text-defualt": "#ffffff" } }"##),
    ] {
        fs::create_dir_all(themes.join(name)).map_err(|error| error.to_string())?;
        fs::write(themes.join(name).join("theme.json"), manifest).map_err(|error| error.to_string())?;
    }
    // Installing approved them all; one is left for the user to look at.
    protoncord_sandbox::grants::forget(&home.join("data"), "protonncord.secure-messaging")
        .map_err(|error| format!("cannot forget an approval: {error}"))?;
    // Give the manual check a signed fixture only after the scheduled
    // startup check failed. No real release is fetched or installed.
    let fixture = home.join("fixture");
    let key = crate::release::for_a_test(&fixture, env!("CARGO_PKG_VERSION"), b"fixture")?;
    let release = home.join("release");
    let from = release.to_string_lossy().into_owned();
    let phoenix = Phoenix::launch(&home, &[("PROTONCORD_UPDATE_FROM", &from), ("PROTONCORD_UPDATE_KEY", &key)])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let ui = Ui {
        window,
        captures: home.join("captures"),
        phoenix: &phoenix,
    };
    fs::create_dir_all(&ui.captures).map_err(|error| error.to_string())?;
    ui.open_settings()?;
    ui.group_in_view("settings")?;
    ui.open("Plugins")?;
    ui.wait_for(plugins_page, "the Plugins page", "plugins")?;
    // The plugins that are on come first: here Translate, before every
    // other. It has a button for what there is to set, and the ones that
    // are off have none.
    let grid = |name: &str, wide: bool| -> Result<Vec<Line>> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (capture, mut lines) = ui.read(name)?;
            lines.extend(ui.read_closely(&capture)?);
            let at = |title: &str| lines.iter().find(|line| loose(&line.text) == loose(title)).cloned();
            // In three columns, a third plugin is level with the first.
            if let (Some(on), Some(one), Some(two), Some(three)) = (at("Translate"), at("Agents"), at("AlwaysExpandRoles"), at("AlwaysTrust"))
                && on.bottom < one.y
                && (one.y - two.y).abs() < 12
                && ((one.y - three.y).abs() < 12) == wide
            {
                return Ok(lines);
            }
            if Instant::now() > deadline {
                return Err(ui.failure("the plugins are not listed with the ones that are on first, in the layout chosen", name, &lines));
            }
            thread::sleep(Duration::from_millis(400));
        }
    };
    let lines = grid("plugins-grid", false)?;
    let gears = |title: &str| ui.gear_on("plugins-grid", title).map(|gear| gear.is_some());
    if !gears("Translate")? || gears("Agents")? || gears("AlwaysTrust")? {
        return Err(ui.failure("a gear is not on the one plugin that is on, alone", "plugins-grid", &lines));
    }
    println!("The plugins that are on come first, and only they have a gear.");
    let (x, y) = ui.icon_at_end("Plugins", 1, "plugins-layout")?;
    screen::hover(ui.window, x, y);
    thread::sleep(Duration::from_millis(1500));
    ui.read("plugins-layout-hover")?;
    screen::click(ui.window, x, y);
    grid("plugins-three", true)?;
    screen::click(ui.window, x, y);
    thread::sleep(Duration::from_millis(900));
    ui.read("plugins-one")?;
    screen::click(ui.window, x, y);
    grid("plugins-two", false)?;
    println!("The layout button goes through three, one and two columns.");
    // The categories are a dropdown beside the search; picking one lists
    // its plugins, and its first option lists them all again.
    let all = |text: &str| loose(text).starts_with(&loose("All categories"));
    let categories = ui.wait_for(all, "the categories dropdown", "plugins-all")?;
    ui.choose_from(&categories, "categories", "", "Appearance", "plugins-categories")?;
    // The dropdown shows the category in place of "All categories".
    let picked = |line: &Line| line.text == "Appearance" && (line.y - categories.y).abs() < 12 && (line.x - categories.x).abs() < 12;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (_, lines) = ui.read("plugins-category")?;
        if lines.iter().any(picked) && !lines.iter().any(|line| all(&line.text)) {
            break;
        }
        if Instant::now() > deadline {
            return Err(ui.failure("the dropdown does not show the category picked", "plugins-category", &lines));
        }
        thread::sleep(Duration::from_millis(500));
    }
    let shown = ui.label_at(&categories, "Appearance", "plugins-category")?;
    ui.choose_from(&shown, "categories", "", "All categories", "plugins-every-category")?;
    ui.wait_for(all, "every category again", "plugins-reset")?;
    // An open list lights the option the mouse is on.
    let categories = ui.wait_for(all, "the categories dropdown", "plugins-reset")?;
    ui.hover_lights(&categories, "Activity", "Appearance", "plugins-hover")?;
    println!("A dropdown's list lights the option under the mouse.");
    // The search leaves only what it finds.
    ui.search("Search plugins", "transl", "plugins-reset")?;
    ui.wait_for(|text| text == "Translate", "Translate found by the search", "plugins-search")?;
    // The search is a text field as any other: Ctrl+A selects what is in
    // it, and what is typed next takes its place.
    const VK_A: usize = 0x41;
    screen::press_with_control(ui.phoenix.pid, ui.window, VK_A, 0x1e)?;
    ui.read("plugins-search-selected")?;
    screen::type_text(ui.window, "animal");
    ui.wait_for(|text| text == "Animalese", "what was typed over the selected search", "plugins-search-replaced")?;
    let (_, lines) = ui.read("plugins-search-replaced")?;
    if lines.iter().any(|line| line.text == "Translate") {
        return Err(ui.failure("typing over a selected search added to it", "plugins-search-replaced", &lines));
    }
    screen::press_with_control(ui.phoenix.pid, ui.window, VK_A, 0x1e)?;
    screen::type_text(ui.window, "transl");
    ui.wait_for(|text| text == "Translate", "Translate found by the search again", "plugins-search")?;
    println!("Ctrl+A selects a field's text, and typing replaces it.");
    // The mouse works in a field as in any other. With the same word in
    // it twice, the middle of what is drawn is between the two: a press
    // there puts the caret after the first, and nowhere else leaves one
    // "transl" when half the text is taken out.
    const VK_DELETE: usize = 0x2e;
    // The field has the keyboard, and its caret may be read as a letter.
    let typed = |text: &str| past_icon(text).starts_with("transl") && past_icon(text).chars().count() <= 8;
    let field = ui.wait_for(typed, "the search with what was typed", "field-mouse")?;
    let twice = |name: &str| -> Result<Line> {
        screen::press_with_control(ui.phoenix.pid, ui.window, VK_A, 0x1e)?;
        screen::type_text(ui.window, "transltransl");
        ui.gone("Translate", "the search for one word twice still finds Translate", name)?;
        ui.field_at(&field, |text| text.chars().count() >= 10, "the word twice", name)
    };
    let found = |what: &str, name: &str| {
        ui.wait_for(|text| text == "Translate", what, name).map_err(|error| format!("{what} did not leave \"transl\": {error}"))
    };
    // Dragged from the middle past the end, the second half is selected.
    let text = twice("field-drag-right")?;
    let (middle, level) = text.center();
    screen::press_and_move(ui.window, (middle, level), (text.right + 40, level));
    thread::sleep(Duration::from_millis(400));
    ui.read("field-dragged-right")?;
    screen::press_key(ui.window, VK_DELETE, 0x53);
    found("deleting what a drag from the middle to the end selected", "field-drag-right-deleted")?;
    // Dragged from the middle back past the start, the first half is.
    let text = twice("field-drag-left")?;
    let (middle, level) = text.center();
    screen::press_and_move(ui.window, (middle, level), (text.x - 10, level));
    thread::sleep(Duration::from_millis(400));
    ui.read("field-dragged-left")?;
    screen::press_key(ui.window, VK_DELETE, 0x53);
    found("deleting what a drag from the middle to the start selected", "field-drag-left-deleted")?;
    // A field without the keyboard takes it with a click, the caret where
    // the click was: Shift+End selects from there to the end.
    let text = twice("field-click")?;
    screen::press_enter(ui.window);
    thread::sleep(Duration::from_millis(400));
    let (middle, level) = text.center();
    screen::click(ui.window, middle, level);
    thread::sleep(Duration::from_millis(600));
    screen::press_with_shift(ui.phoenix.pid, ui.window, VK_END, 0x4f)?;
    ui.read("field-clicked")?;
    screen::press_key(ui.window, VK_DELETE, 0x53);
    found("deleting from where a click put the caret to the end", "field-click-deleted")?;
    // Shift and a click select from the caret, at the end of what was
    // typed, back to the click.
    let text = twice("field-shift-click")?;
    let (middle, level) = text.center();
    screen::hold_shift(ui.phoenix.pid, ui.window, true)?;
    screen::click(ui.window, middle, level);
    thread::sleep(Duration::from_millis(400));
    screen::hold_shift(ui.phoenix.pid, ui.window, false)?;
    ui.read("field-shift-clicked")?;
    screen::press_key(ui.window, VK_DELETE, 0x53);
    found("deleting from a Shift+click back from the caret", "field-shift-click-deleted")?;
    // A double click selects the word under it.
    screen::press_with_control(ui.phoenix.pid, ui.window, VK_A, 0x1e)?;
    screen::type_text(ui.window, "zzzz transl");
    ui.gone("Translate", "the search for two words still finds Translate", "field-word")?;
    let text = ui.field_at(&field, |text| loose(text).starts_with("zzzz"), "the two words", "field-word")?;
    screen::double_click(ui.window, text.x + (text.right - text.x) / 8, text.center().1);
    thread::sleep(Duration::from_millis(400));
    ui.read("field-word-selected")?;
    screen::press_key(ui.window, VK_DELETE, 0x53);
    found("deleting the word a double click selected", "field-word-deleted")?;
    // A third click takes everything: what is typed next replaces it.
    // The caret, where the first word was, may be read as a letter.
    let text = ui.field_at(&field, |text| loose(text).ends_with(&loose("transl")) && loose(text).len() <= 7, "the word left", "field-word-deleted")?;
    let (middle, level) = text.center();
    screen::triple_click(ui.window, middle, level);
    thread::sleep(Duration::from_millis(400));
    ui.read("field-all-selected")?;
    screen::type_text(ui.window, "animal");
    ui.wait_for(|text| text == "Animalese", "what was typed over a triple click", "field-all-replaced")?;
    ui.gone("Translate", "typing after a triple click added to the search", "field-all-replaced")?;
    // Keys pressed, where the steps above posted characters: Phoenix's own
    // loop makes the characters of them, as it does of a keyboard's keys.
    screen::press_with_control(ui.phoenix.pid, ui.window, VK_A, 0x1e)?;
    screen::type_keys(ui.window, "transl");
    ui.wait_for(|text| text == "Translate", "what its letter keys typed into the search", "field-keys")?;
    ui.gone("Animalese", "letter keys typed after what was selected", "field-keys")?;
    println!("Letter keys pressed in a field type their letters, as a keyboard's do.");
    // Ctrl and Shift held as Windows itself reports them to Phoenix's
    // thread, where the steps above had the host told they were.
    const VK_SHIFT: usize = 0x10;
    const VK_CONTROL: usize = 0x11;
    const VK_HOME: usize = 0x24;
    const VK_LSHIFT: usize = 0xa0;
    const VK_LCONTROL: usize = 0xa2;
    screen::press_with_key_state(ui.window, &[VK_CONTROL, VK_LCONTROL], VK_A, 0x1e)?;
    screen::type_keys(ui.window, "animal");
    ui.wait_for(|text| text == "Animalese", "what was typed after Ctrl+A with Ctrl in Windows' key state", "field-key-state")?;
    ui.gone("Translate", "Ctrl in Windows' key state did not select the search", "field-key-state")?;
    screen::press_with_key_state(ui.window, &[VK_SHIFT, VK_LSHIFT], VK_HOME, 0x47)?;
    ui.read("field-key-state-selected")?;
    screen::press_key(ui.window, VK_DELETE, 0x53);
    ui.wait_for(|text| text == "AlwaysTrust", "every plugin once Shift+Home and Delete emptied the search", "field-key-state-emptied")?;
    println!("Ctrl and Shift select in a field when Windows' own key state says they are held.");
    // What an input method finished composing, left in the window's input
    // context as one leaves it.
    screen::compose(ui.window, "transl")?;
    ui.wait_for(|text| text == "Translate", "what an input method composed in the search", "field-composed")?;
    ui.gone("AlwaysTrust", "an input method's text did not reach the search", "field-composed")?;
    println!("Text an input method finished composing is typed into the focused field.");
    println!("A click puts a field's caret where it lands, Shift+click and a drag select, a double click takes a word and a third everything.");
    ui.open("Diagnostics")?;
    ui.wait_for(|text| loose(text) == loose("Phoenix compatibility"), "the Developer page", "developer")?;
    ui.phoenix.wait_for_log("no update check", 1, Duration::from_secs(10))?;
    fs::rename(&fixture, &release).map_err(|error| error.to_string())?;
    ui.press("Check for updates", "diagnostics-update")?;
    ui.wait_for(|text| loose(text).contains("uptodate"), "manual update check", "diagnostics-current")?;
    ui.press("Run checks", "developer")?;
    ui.wait_for(|text| text == "Plugin sandbox", "what the checks found", "developer-checked")?;
    ui.open("Plugins")?;
    // Its gear and the rest of its tile lead to the same page.
    ui.wait_for(plugins_page, "the Plugins page", "plugins")?;
    let (x, y) = ui.gear_on("plugins", "Translate")?.ok_or("no gear on Translate's tile")?;
    screen::click(ui.window, x, y);
    ui.wait_for(|text| text == "Permissions", "Translate's page", "translate-settings")?;
    screen::mouse_history(ui.window, false);
    ui.wait_for(plugins_page, "mouse Back to Plugins", "plugins-mouse-back")?;
    screen::mouse_history(ui.window, true);
    ui.wait_for(|text| text == "Translate with", "mouse Forward to Translate", "plugins-mouse-forward")?;
    ui.wait_for(|text| text.contains("Version "), "who made the plugin", "translate-settings")?;
    ui.press("Permissions", "translate-permissions-open")?;
    ui.wait_for(|text| text == "Read 4 environment variables", "permission summary", "translate-permissions")?;
    let sites = "Connect to 6 sites";
    let variables = "Read 4 environment variables";
    let details = |name: &str, sites_open: bool, variables_open: bool| -> Result {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (capture, mut lines) = ui.read(name)?;
            lines.extend(ui.read_closely(&capture)?);
            // OCR drops the entire line of underscored variable names.
            // Look for text ink between each label and the next row instead.
            // The unthemed test window uses light text on dark surfaces.
            let expanded = |title: &str| -> Option<bool> {
                let row = lines.iter().find(|line| loose(&line.text) == loose(title))?;
                let y = row.center().1;
                let width = (row.right - row.x).min(180);
                let ink = (y + 21..(y + 46).min(capture.height))
                    .flat_map(|y| (row.x.max(0)..(row.x + width).min(capture.width)).map(move |x| (x, y)))
                    .filter(|&(x, y)| capture.pixel(x, y)[1] > 100)
                    .count();
                Some(ink > 40)
            };
            // The title of the list says so where one of them is off.
            let allowed = !lines.iter().any(|line| loose(&line.text).replace('s', "5").ends_with("4of5"));
            if allowed && expanded(sites) == Some(sites_open) && expanded(variables) == Some(variables_open) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ui.failure("permission details changed another row or its switch", name, &lines));
            }
            thread::sleep(Duration::from_millis(250));
        }
    };
    ui.press(sites, "translate-permissions")?;
    details("translate-sites", true, false)?;
    ui.press(variables, "translate-sites")?;
    details("translate-both", true, true)?;
    ui.press(sites, "translate-both")?;
    details("translate-variables", false, true)?;
    ui.press(variables, "translate-variables")?;
    details("translate-summary", false, false)?;
    let watched = ["Read messages you select", "Change messages before they are sent", "Read 4 environment variables"];
    ui.toggle("Read 4 environment variables", "translate-permissions")?;
    for frame in 0..8 {
        let name = format!("translate-restarting-{frame}");
        let (_, lines) = ui.read(&name)?;
        for row in watched {
            if !lines.iter().any(|line| loose(&line.text) == loose(row)) {
                return Err(ui.failure(&format!("{row} left Translate's page while the plugin restarted"), &name, &lines));
            }
        }
    }
    ui.phoenix.wait_for_log("[protonncord.translate] active", 2, Duration::from_secs(20))?;
    ui.wait_for(|text| loose(text).replace('s', "5").ends_with("4of5"), "how many permissions are left on", "translate-denied")?;
    ui.toggle("Read 4 environment variables", "translate-restarted")?;
    ui.phoenix.wait_for_log("[protonncord.translate] active", 3, Duration::from_secs(20))?;
    ui.press("Permissions", "translate-permissions-close")?;
    ui.scroll_to("Translate with", false, "translate-top")?;
    println!("Translate's settings stayed on its page while a permission change restarted it.");
    // Its settings are chosen on its page, from dropdowns: a provider's
    // key field comes with it, and a language is found by typing.
    let saved = home.join("data").join("protonncord.translate").join("settings.json");
    let saved_has = |wanted: &str, what: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = fs::read_to_string(&saved).unwrap_or_default();
            if text.contains(wanted) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("Translate did not save {what}: {text:?}"));
            }
            thread::sleep(Duration::from_millis(200));
        }
    };
    ui.choose("Translate with", "", "OpenAI", "translate-service")?;
    ui.wait_for(|text| loose(text) == loose("OpenAI key"), "the key field OpenAI asks for", "translate-openai")?;
    saved_has("\"provider\": \"openai\"", "the provider chosen")?;
    // The list closed as OpenAI was picked: no other service is on the page.
    let (_, lines) = ui.read("translate-openai")?;
    if lines.iter().any(|line| loose(&line.text) == loose("DeepL Free")) {
        return Err(ui.failure("the dropdown stayed open after an option was picked", "translate-openai", &lines));
    }
    ui.choose("To", "germ", "German", "translate-language")?;
    saved_has("\"target_language\": \"de\"", "the language picked")?;
    // The dropdown has the keyboard still, and a caret after its option
    // that blinks: read with the last letter now and then.
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let shown = ui.beside("To", "translate-picked")?;
        if loose(&shown.text).starts_with(&loose("German")) {
            break;
        }
        if Instant::now() > deadline {
            return Err(format!("the To dropdown shows {:?} after German was picked", shown.text));
        }
        thread::sleep(Duration::from_millis(300));
    }
    let from = ui.beside("From", "translate-wheel")?;
    ui.wheel_keeps_light(&from, "translate-wheel")?;
    println!("The light in a dropdown's list stays under the mouse while the wheel turns the list.");
    ui.choose("Translate with", "", "Google Translate", "translate-service-back")?;
    saved_has("\"provider\": \"google-free\"", "Google Translate chosen again")?;
    println!("Translate's provider and language are picked from dropdowns on its page.");
    ui.back("translate-settings")?;
    // Switched off, its page is the same: its settings stay where they were.
    ui.wait_for(plugins_page, "the Plugins page again", "plugins-back")?;
    ui.toggle("Translate", "plugins-back")?;
    ui.phoenix.wait_for_log("[protonncord.translate] unloaded", 3, Duration::from_secs(15))?;
    ui.plugin_settings("Translate", "plugins-translate-off")?;
    ui.wait_for(|text| text == "Permissions", "Translate's page while it is off", "translate-off")?;
    // A choice made while it is off is kept: its dropdown shows it at
    // once, and Translate is told of it as it next starts.
    let kept = home.join("data").join(".pages").join("protonncord.translate.json");
    let kept_is = |index: u64, what: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = fs::read_to_string(&kept).unwrap_or_default();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            if value["chosen"]["provider"] == index {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("{what} was not kept: {text:?}"));
            }
            thread::sleep(Duration::from_millis(200));
        }
    };
    ui.choose("Translate with", "", "Kagi", "translate-off-service")?;
    kept_is(4, "the service chosen while Translate was off")?;
    let dropdown = ui.beside("Translate with", "translate-off-chosen")?;
    if !loose(&dropdown.text).starts_with("kagi") {
        return Err(format!("the dropdown of a plugin that is off shows {:?} after Kagi was chosen", dropdown.text));
    }
    // The keyboard moves through an open list: one up from Kagi is DeepL
    // Pro, and Enter chooses it.
    let (x, y) = dropdown.center();
    screen::click(ui.window, x, y);
    thread::sleep(Duration::from_millis(600));
    screen::press_up(ui.window);
    thread::sleep(Duration::from_millis(400));
    ui.read("translate-off-keys")?;
    screen::press_enter(ui.window);
    kept_is(3, "the service chosen with the keyboard")?;
    // Switched on from its page, it starts with what was chosen.
    ui.toggle("Translate", "translate-off-chosen")?;
    ui.phoenix.wait_for_log("[protonncord.translate] active", 4, Duration::from_secs(20))?;
    saved_has("\"provider\": \"deepl-pro\"", "the service chosen while it was off")?;
    println!("A choice made on a switched-off plugin's page is kept, and the keyboard chooses from an open list.");
    ui.back("translate-off")?;
    ui.search("transl", "questif", "plugins-back")?;
    ui.plugin_settings("Questify", "plugins-questify")?;
    // Questify has never run here: its page is the one its manifest
    // declares, and a switch on it can be changed for when it does run.
    ui.wait_for(|text| text == "Hide the Quest Bar", "the settings a plugin that never ran declares", "plugin-off")?;
    let (_, lines) = ui.read("plugin-off")?;
    if lines.iter().any(|line| loose(&line.text) == "checknow") {
        return Err(ui.failure("a plugin that never ran shows a button only it can answer", "plugin-off", &lines));
    }
    ui.toggle("Hide the Quest Bar", "plugin-off")?;
    let kept = home.join("data").join(".pages").join("protonncord.questify.json");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = fs::read_to_string(&kept).unwrap_or_default();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        if value["pending"]["hide-quest-bar"] == true {
            break;
        }
        if Instant::now() > deadline {
            return Err(format!("the switch changed while Questify was off was not kept: {text:?}"));
        }
        thread::sleep(Duration::from_millis(200));
    }
    ui.read("plugin-off-changed")?;
    ui.back("plugin-off")?;
    // DiscordMCP's page: what tools may do, each a switch, and once it
    // runs how to connect one. Its Copy buttons are left alone: the
    // clipboard is the user's.
    ui.wait_for(plugins_page, "the Plugins page again", "plugins-back")?;
    // Not its whole name: the search box would then read as the plugin's row.
    ui.search("questif", "discordm", "plugins-back")?;
    ui.wait_for(|text| loose(text) == loose("DiscordMCP"), "DiscordMCP found by the search", "plugins-mcp")?;
    ui.toggle("DiscordMCP", "plugins-mcp")?;
    ui.phoenix.wait_for_log("[protonncord.discord-mcp] active", 1, Duration::from_secs(20))?;
    ui.plugin_settings("DiscordMCP", "plugins-mcp")?;
    ui.wait_for(|text| loose(text) == loose("What tools may do"), "DiscordMCP's switches", "discord-mcp")?;
    ui.scroll_to("Connect a tool", true, "discord-mcp-connect")?;
    ui.wait_for(|text| loose(text) == loose("No tool is connected"), "whether a tool is connected", "discord-mcp-connect")?;
    let (x, y) = ui.scroll_to("Permissions", true, "discord-mcp-folded")?.center();
    screen::click(ui.window, x, y);
    // Not its last row, Clipboard: the reader takes that word for another.
    ui.scroll_to("Add to Discord's interface", true, "discord-mcp-permissions")?;
    ui.back("discord-mcp")?;
    ui.wait_for(plugins_page, "the Plugins page again", "plugins-back")?;
    ui.toggle("DiscordMCP", "plugins-mcp-off")?;
    ui.phoenix.wait_for_log("[protonncord.discord-mcp] unloaded", 1, Duration::from_secs(15))?;
    // Nobody has approved Secure Messaging here: its switch asks first.
    ui.search("discordm", "secure", "plugins-back")?;
    ui.wait_for(|text| text == "Secure Messaging", "Secure Messaging found by the search", "plugins-secure")?;
    ui.toggle("Secure Messaging", "plugins-secure")?;
    ui.wait_for(|text| loose(text) == "turnon", "what Secure Messaging asks for", "plugin-review")?;
    ui.back("plugin-review")?;
    ui.wait_for(plugins_page, "the Plugins page after declining", "plugins-declined")?;
    // Approved, it makes this test a key of its own and shows it: its own
    // page takes the place of the question.
    ui.toggle("Secure Messaging", "plugins-declined")?;
    ui.wait_for(|text| loose(text) == "turnon", "what Secure Messaging asks for again", "plugin-review")?;
    ui.press("Turn on", "plugin-review")?;
    ui.phoenix.wait_for_log("[protonncord.secure-messaging] active", 1, Duration::from_secs(20))?;
    ui.wait_for(|text| loose(text) == loose("Link previews"), "Secure Messaging's settings", "secure-messaging")?;
    ui.back("secure-messaging")?;
    ui.wait_for(plugins_page, "the Plugins page again", "plugins-back")?;
    // The theme last: a switch is found by Phoenix's own colour for one.
    ui.open("Themes")?;
    ui.wait_for(|text| text == "Christmas Cat", "the Themes page", "themes")?;
    ui.press("Christmas Cat", "themes")?;
    thread::sleep(Duration::from_millis(1500));
    ui.read("themes-on")?;
    ui.open("Plugins")?;
    ui.wait_for(plugins_page, "the Plugins page in the theme", "plugins-themed")?;
    // Out of settings by its own cross, to Phoenix in the theme.
    let (settings, _) = ui.read("plugins-themed")?;
    screen::click(ui.window, settings.width - 32, 64);
    thread::sleep(Duration::from_millis(2500));
    ui.read("main-themed")?;
    println!("Captures: {}", ui.captures.display());
    Ok(())
}

/// `update-check`: a separate Phoenix told of a newer release, in a folder
/// and signed with a key that are both the test's. The host must fetch it,
/// leave it for the launcher, and offer to restart Discord in settings.
/// Restarting is only asked for: a Phoenix with a folder of its own is
/// never restarted, since it would come back as the installed one.
pub fn update() -> Result {
    files::build()?;
    let home = files::test_home("update")?;
    phoenix::install_diagnostics(&home)?;
    let release = home.join("release");
    let setup = b"a test's release: not a program, and never run";
    let key = crate::release::for_a_test(&release, "99.0.0", setup)?;
    let from = release.to_string_lossy().into_owned();
    let phoenix = Phoenix::launch(&home, &[("PROTONCORD_UPDATE_FROM", &from), ("PROTONCORD_UPDATE_KEY", &key)])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?;
    screen::send_to_back(window);
    let ui = Ui { window, captures: home.join("captures"), phoenix: &phoenix };

    ui.phoenix.wait_for_log("ProtonnCord 99.0.0 is ready", 1, Duration::from_secs(60))?;
    let updates = home.join("updates");
    let staged = updates.join("ProtonnCord-Setup-99.0.0.exe");
    if fs::read(&staged).ok().as_deref() != Some(&setup[..]) {
        return Err(format!("the release was not left for the launcher at {}", staged.display()));
    }
    let ready = fs::read_to_string(updates.join("ready.json")).unwrap_or_default();
    if !ready.contains("ProtonnCord-Setup-99.0.0.exe") {
        return Err(format!("what the launcher runs does not name the release: {ready}"));
    }
    println!("A newer signed release was fetched and left for the launcher.");

    ui.open_settings()?;
    ui.group_in_view("settings")?;
    ui.open("Plugins")?;
    ui.wait_for(|text| loose(text).contains("isready") && text.contains("99"), "the update in settings", "update")?;
    // OCR drops a letter of white on the button's colour now and then.
    let (x, y) = ui.wait_for(|text| loose(text).starts_with("restartdisc"), "the Restart Discord button", "update")?.center();
    screen::click(ui.window, x, y);
    ui.phoenix.wait_for_log("restart asked for", 1, Duration::from_secs(15))?;
    ui.read("update-after")?;
    println!("Settings said the update is ready, and its button asked for the restart.");
    println!("Captures: {}", ui.captures.display());
    Ok(())
}
