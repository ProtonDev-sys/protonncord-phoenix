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

impl Ui<'_> {
    /// Captures the window, saves the capture under `name`, and reads it.
    pub(crate) fn read(&self, name: &str) -> Result<(Capture, Vec<Line>)> {
        let capture = screen::capture(self.window)?;
        capture.save(&self.captures.join(format!("{name}.bmp")));
        let lines = screen::read_text(&capture)?;
        Ok((capture, lines))
    }

    fn failure(&self, what: &str, name: &str, lines: &[Line]) -> String {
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
    fn read_closely(&self, capture: &Capture) -> Result<Vec<Line>> {
        // Right of the settings sidebar, as far as the page's rows reach.
        screen::read_text_in(capture, (capture.width * 2 / 5, 0, capture.width * 3 / 4, capture.height), 2)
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
        let (_, lines) = self.read(name)?;
        if lines.iter().any(|line| test(&line.text)) {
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
                        line.text == "Search"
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
            if let Some(row) = row
                && positions.len() >= 3
                && positions[positions.len() - 3..]
                    .iter()
                    .all(|position| *position == Some((row.x, row.y)))
            {
                return Ok(row);
            }
            last = lines;
            thread::sleep(Duration::from_millis(250));
        }
        Err(self.failure(
            &format!("no settled {label} row under the ProtonnCord heading"),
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
    fn switch(&self, title: &str, name: &str) -> Result<(i32, i32)> {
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
        // only in size, as in P and C.
        let line = lines
            .iter()
            .find(|line| line.text.eq_ignore_ascii_case(title))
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
                Ok((middle, run.y))
            }
            None => Err(self.failure(&format!("no switch on the {title} row"), name, &lines)),
        }
    }

    fn toggle(&self, title: &str, name: &str) -> Result {
        let (x, y) = self.switch(title, name)?;
        screen::click(self.window, x, y);
        Ok(())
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
    fn search(&self, shown: &str, text: &str, name: &str) -> Result {
        let (x, y) = self.wait_for(|line| line == shown, &format!("the field that shows {shown}"), name)?.center();
        screen::click(self.window, x, y);
        thread::sleep(Duration::from_millis(400));
        if !shown.starts_with("Search") {
            screen::press_backspace(self.window, shown.chars().count());
        }
        screen::type_text(self.window, text);
        Ok(())
    }

    /// Scrolls the page until a line reads `title` clear of its edges:
    /// down the page, or back up it. A page of rows may be longer than
    /// the window.
    pub(crate) fn scroll_to(&self, title: &str, down: bool, name: &str) -> Result<Line> {
        let mut last = Vec::new();
        for _ in 0..24 {
            let (capture, lines) = self.read(name)?;
            let found = lines
                .iter()
                .find(|line| loose(&line.text) == loose(title) && line.y > 120 && line.bottom < capture.height - 90);
            if let Some(line) = found {
                return Ok(line.clone());
            }
            // Over the page, right of the settings sidebar.
            screen::scroll(self.window, capture.width / 2 + 100, capture.height / 2, if down { -3 } else { 3 });
            thread::sleep(Duration::from_millis(700));
            last = lines;
        }
        Err(self.failure(&format!("scrolling the page did not bring up {title}"), name, &last))
    }

    /// Leaves a plugin's page by its Back button, at the page's top:
    /// scrolled back to, where the page was scrolled down.
    pub(crate) fn back(&self, name: &str) -> Result {
        let (x, y) = self.scroll_to("Back", false, name)?.center();
        screen::click(self.window, x, y);
        Ok(())
    }

    /// What stands at the end of the row titled `title`, the first of
    /// that title down the page: the words in its text field or on its
    /// dropdown, right of the title and level with the row.
    pub(crate) fn beside(&self, title: &str, name: &str) -> Result<Line> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (_, lines) = self.read(name)?;
            let row = lines.iter().filter(|line| loose(&line.text) == loose(title)).min_by_key(|line| line.y);
            let control = row.and_then(|row| {
                lines
                    .iter()
                    .filter(|line| {
                        let middle = line.center().1;
                        line.x > row.right + 40 && middle > row.y - 12 && middle < row.bottom + 36
                    })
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
        let field = self.beside(title, name)?;
        let (x, y) = field.center();
        screen::click(self.window, x, y);
        thread::sleep(Duration::from_millis(400));
        // A placeholder is not text: an empty field has nothing to erase.
        if !matches!(field.text.as_str(), "Type here" | "Paste it here") {
            screen::press_backspace(self.window, field.text.chars().count() + 4);
        }
        screen::type_text(self.window, text);
        thread::sleep(Duration::from_millis(300));
        screen::press_enter(self.window);
        Ok(())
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
        let (_, lines) = self.read(name)?;
        lines
            .iter()
            .find(|line| loose(&line.text) == loose(text) && (line.y - was.y).abs() < 12 && (line.x - was.x).abs() < 12)
            .cloned()
            .ok_or_else(|| self.failure(&format!("the dropdown does not show {text}"), name, &lines))
    }

    /// Chooses `option` in the dropdown that shows `dropdown`.
    fn choose_from(&self, dropdown: &Line, title: &str, typed: &str, option: &str, name: &str) -> Result {
        let (x, y) = dropdown.center();
        screen::click(self.window, x, y);
        thread::sleep(Duration::from_millis(500));
        if !typed.is_empty() {
            screen::type_text(self.window, typed);
            thread::sleep(Duration::from_millis(500));
        }
        let open = format!("{name}-open");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (_, lines) = self.read(&open)?;
            let listed = lines
                .iter()
                .filter(|line| line.y > dropdown.bottom && line.right > dropdown.x - 260 && loose(&line.text) == loose(option))
                .min_by_key(|line| line.y);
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

    /// Clicks Settings on the plugin titled `title`: the button in its card's
    /// footer, below and to the right of its title.
    fn plugin_settings(&self, title: &str, name: &str) -> Result {
        // OCR reads a capital I as l now and then, as in "SaveFavoriteGlFs".
        let title = self.wait_for(|text| loose(text) == loose(title), &format!("{title} on the Plugins page"), name)?;
        let (capture, mut lines) = self.read(name)?;
        lines.extend(self.read_closely(&capture)?);
        let (x, y) = lines
            .iter()
            .filter(|line| {
                loose(&line.text) == "settings"
                    && line.x > title.x
                    && line.x - title.x < 420
                    && line.y >= title.y - 16
                    && line.y - title.y < 180
            })
            .min_by_key(|line| (line.y - title.y).abs() + (line.x - title.x))
            .ok_or_else(|| self.failure(&format!("no Settings button under {}", title.text), name, &lines))?
            .center();
        screen::click(self.window, x, y);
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
                    line.text == "Search" && line.y > profile.y && line.y < profile.y + 120 && (line.x - profile.x).abs() < 120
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
fn loose(text: &str) -> String {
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

    let plugins_page = |text: &str| on_of(text).is_some() || text == "None installed";
    ui.open("Plugins")?;
    ui.expect(plugins_page, "the Plugins page", "plugins")?;
    println!("One click on Plugins rendered the Plugins page.");
    // OCR reads the middle dot as a bullet.
    let themes_page = |text: &str| text.starts_with("Using") && text.ends_with("own colours");
    ui.open("Themes")?;
    ui.expect(
        |text| text.ends_with("Using Midnight Orchid"),
        "the saved theme",
        "themes",
    )?;
    ui.toggle("Midnight Orchid", "theme-initial-off")?;
    ui.expect(themes_page, "Discord's own colours", "themes-initial-off")?;
    println!("One click on Themes rendered the Themes page.");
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

    // OCR may read a leading 0 as O and a 1 as l.
    let count = |enabled: &[char]| {
        let enabled = enabled.to_vec();
        move |text: &str| {
            on_of(text) == Some(1) && text.starts_with(enabled.as_slice())
        }
    };
    let title = "ProtonCord Diagnostics";
    ui.toggle(title, "toggle")?;
    ui.expect(count(&['0', 'O']), "0 of 1 on", "disabled")?;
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
    ui.expect(count(&['0', 'O']), "0 of 1 on", "back-from-settings")?;
    ui.toggle(title, "toggle-off")?;
    ui.expect(count(&['1', 'l', 'I']), "1 of 1 on", "enabled")?;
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
    ui.expect(|text| loose(text) == loose("Phoenix hooks"), "the Developer page", "developer")?;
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

    let theme = "Midnight Orchid";
    ui.toggle(theme, "theme-on")?;
    ui.expect(
        |text| text.ends_with("Using Midnight Orchid"),
        "the example theme active",
        "theme-active",
    )?;
    let (active_cap, _) = ui.read("theme-active-color")?;
    let active_bg = active_cap.pixel(sample.0, sample.1);
    if active_bg == original_bg {
        return Err(format!(
            "turning Midnight Orchid on did not recolour Phoenix (still {active_bg:?})"
        ));
    }

    ui.toggle(theme, "theme-active-switch")?;
    ui.expect(themes_page, "Discord's colours again", "theme-off")?;
    let (off_cap, _) = ui.read("theme-off-color")?;
    let reverted_bg = off_cap.pixel(sample.0, sample.1);
    if reverted_bg != original_bg {
        return Err(format!(
            "turning Midnight Orchid off did not restore Discord's colours (expected {original_bg:?}, got {reverted_bg:?})"
        ));
    }
    if fs::read_to_string(home.join("themes").join(".active")).is_ok() {
        return Err("turning the theme off left it saved as active".into());
    }
    println!(
        "The theme switch recoloured Phoenix live ({original_bg:?} -> {active_bg:?}) and restored Discord's colours ({reverted_bg:?})."
    );

    // Folders dropped in while Phoenix runs. The plugin arrives switched on
    // and asking for the network. Nobody here approved that, so it does not
    // run and its switch shows off. The switch only shows what it asks for;
    // "Allow and turn on" under that approves it. Its DLL belongs to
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
    ui.expect(|text| on_of(text) == Some(2) && text.starts_with(['1', 'l', 'I']), "1 of 2 on", "dropped-off")?;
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
    // Each permission has a switch of its own on the plugin's page.
    ui.toggle("Internet", "dropped-permission")?;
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
    ui.toggle("Damaged Image", "broken-damaged")?;
    ui.wait_for(|text| loose(text).contains(&loose("couldn'tshowthebackground")), "the damaged image's error", "broken-damaged-on")?;
    ui.phoenix.wait_for_log("could not load", 1, Duration::from_secs(10))?;
    ui.toggle("Damaged Image", "broken-damaged-off")?;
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

/// How many plugins the Plugins page counts, from its "2 of 5 on". OCR
/// reads a one as an l or an I, a zero as an o, and drops the spaces.
fn on_of(text: &str) -> Option<usize> {
    let number = |text: &str| {
        let digits: String = text
            .chars()
            .map(|c| match c {
                'l' | 'I' | 'i' | '|' => '1',
                'o' | 'O' => '0',
                c => c,
            })
            .collect();
        (!digits.is_empty()).then(|| digits.parse::<usize>().ok()).flatten()
    };
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let (on, rest) = text.split_once("of")?;
    number(on)?;
    number(rest.strip_suffix("on")?)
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
    let phoenix = Phoenix::launch(&home, &[])?;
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
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page", "plugins")?;
    // The categories are a dropdown under the search; picking one lists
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
    // The dropdown beside it lists the plugins that are on, or off: only
    // Translate is on here.
    let every = |text: &str| loose(text) == loose("All plugins");
    let states = ui.wait_for(every, "the dropdown of plugins on and off", "plugins-reset")?;
    ui.choose_from(&states, "on and off", "", "Turned on", "plugins-on")?;
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page", "plugins-on")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (_, lines) = ui.read("plugins-on")?;
        let has = |name: &str| lines.iter().any(|line| line.text == name);
        if has("Translate") && !has("AlwaysTrust") && !lines.iter().any(|line| every(&line.text)) {
            break;
        }
        if Instant::now() > deadline {
            return Err(ui.failure("Turned on does not list only the plugins that are on", "plugins-on", &lines));
        }
        thread::sleep(Duration::from_millis(500));
    }
    let shown = ui.label_at(&states, "Turned on", "plugins-on")?;
    ui.choose_from(&shown, "on and off", "", "All plugins", "plugins-on-and-off")?;
    ui.wait_for(|text| text == "AlwaysTrust", "every plugin again", "plugins-reset")?;
    // Most plugins are further down: the search brings Translate up.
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
    ui.open("Diagnostics")?;
    ui.wait_for(|text| loose(text) == loose("Phoenix hooks"), "the Developer page", "developer")?;
    ui.press("Run checks", "developer")?;
    ui.wait_for(|text| text == "Plugin sandbox", "what the checks found", "developer-checked")?;
    ui.open("Plugins")?;
    ui.plugin_settings("Translate", "plugins")?;
    ui.wait_for(|text| text == "Permissions", "Translate's page", "translate-settings")?;
    // Taking a permission away restarts the plugin. Its page stays as it
    // is the whole time: the settings it published are not taken down and
    // put back.
    // The permissions are under the settings, further down the page:
    // the rows of its settings in view beside them are the ones watched.
    ui.scroll_to("Environment", true, "translate-settings")?;
    let (_, lines) = ui.read("translate-settings")?;
    let watched: Vec<&str> = ["Translate with", "Messages you read", "Messages you send", "Translate what I send"]
        .into_iter()
        .filter(|row| lines.iter().any(|line| line.text == *row))
        .collect();
    if watched.is_empty() {
        return Err(ui.failure("none of Translate's settings is in view beside its permissions", "translate-settings", &lines));
    }
    ui.toggle("Environment", "translate-settings")?;
    for frame in 0..8 {
        let name = format!("translate-restarting-{frame}");
        let (_, lines) = ui.read(&name)?;
        for row in watched.iter().copied().chain(["Permissions"]) {
            if !lines.iter().any(|line| line.text == row) {
                return Err(ui.failure(&format!("{row} left Translate's page while the plugin restarted"), &name, &lines));
            }
        }
    }
    ui.phoenix.wait_for_log("[protonncord.translate] active", 2, Duration::from_secs(20))?;
    ui.toggle("Environment", "translate-restarted")?;
    ui.phoenix.wait_for_log("[protonncord.translate] active", 3, Duration::from_secs(20))?;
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
    let shown = ui.beside("To", "translate-picked")?;
    if !loose(&shown.text).starts_with(&loose("German")) {
        return Err(format!("the To dropdown shows {:?} after German was picked", shown.text));
    }
    ui.choose("Translate with", "", "Google Translate", "translate-service-back")?;
    saved_has("\"provider\": \"google-free\"", "Google Translate chosen again")?;
    println!("Translate's provider and language are picked from dropdowns on its page.");
    ui.back("translate-settings")?;
    // Switched off, its page is the same: its settings stay where they were.
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page again", "plugins-back")?;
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
    ui.search("transl", "questify", "plugins-back")?;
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
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page again", "plugins-back")?;
    // Not its whole name: the search box would then read as the plugin's row.
    ui.search("questify", "discordm", "plugins-back")?;
    ui.wait_for(|text| loose(text) == loose("DiscordMCP"), "DiscordMCP found by the search", "plugins-mcp")?;
    ui.toggle("DiscordMCP", "plugins-mcp")?;
    ui.phoenix.wait_for_log("[protonncord.discord-mcp] active", 1, Duration::from_secs(20))?;
    ui.plugin_settings("DiscordMCP", "plugins-mcp")?;
    ui.wait_for(|text| loose(text) == loose("What tools may do"), "DiscordMCP's switches", "discord-mcp")?;
    ui.scroll_to("Connect a tool", true, "discord-mcp-connect")?;
    ui.wait_for(|text| loose(text) == loose("No tool is connected"), "whether a tool is connected", "discord-mcp-connect")?;
    // Not its last row, Clipboard: the reader takes that word for another.
    ui.scroll_to("Interface", true, "discord-mcp-permissions")?;
    ui.back("discord-mcp")?;
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page again", "plugins-back")?;
    ui.toggle("DiscordMCP", "plugins-mcp-off")?;
    ui.phoenix.wait_for_log("[protonncord.discord-mcp] unloaded", 1, Duration::from_secs(15))?;
    // Nobody has approved Secure Messaging here: its switch asks first.
    ui.search("discordm", "secure", "plugins-back")?;
    ui.wait_for(|text| text == "Secure Messaging", "Secure Messaging found by the search", "plugins-secure")?;
    ui.toggle("Secure Messaging", "plugins-secure")?;
    ui.wait_for(|text| loose(text) == "turnon", "what Secure Messaging asks for", "plugin-review")?;
    ui.press("Not now", "plugin-review")?;
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page after declining", "plugins-declined")?;
    // The theme last: a switch is found by Phoenix's own colour for one.
    ui.open("Themes")?;
    ui.wait_for(|text| text == "Christmas Cat", "the Themes page", "themes")?;
    ui.toggle("Christmas Cat", "themes")?;
    thread::sleep(Duration::from_millis(1500));
    ui.read("themes-on")?;
    ui.open("Plugins")?;
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page in the theme", "plugins-themed")?;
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
