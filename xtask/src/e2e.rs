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

struct Ui {
    window: HWND,
    captures: PathBuf,
    phoenix: Phoenix,
}

impl Ui {
    /// Captures the window, saves the capture under `name`, and reads it.
    fn read(&self, name: &str) -> Result<(Capture, Vec<Line>)> {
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

    fn wait_for(&self, test: impl Fn(&str) -> bool, what: &str, name: &str) -> Result<Line> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (_, lines) = self.read(name)?;
            if let Some(line) = lines.iter().find(|line| test(&line.text)) {
                return Ok(line.clone());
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
            let logout = lines.iter().find(|line| loose(&line.text).ends_with("logout"));
            let row = match (heading, logout) {
                (Some(heading), Some(logout)) if logout.y > heading.y => lines
                    .iter()
                    .find(|line| {
                        line.y > heading.y
                            && line.y < logout.y
                            && line.x < heading.right + 60
                            // OCR may read the row's icon as leading characters.
                            && (loose(&line.text) == loose(label)
                                || line.text.to_ascii_lowercase().ends_with(&format!(" {}", label.to_ascii_lowercase())))
                    })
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

    fn open(&self, label: &str) -> Result {
        let row = self.sidebar_row(label)?;
        if loose(&row.text).contains("logout") {
            return Err("refusing to click Log Out".into());
        }
        let (x, y) = row.center();
        screen::click(self.window, x, y);
        Ok(())
    }

    /// The switch on the row titled `title`: drawn in Phoenix's blurple when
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
        }
        let (capture, lines) = self.read(name)?;
        // OCR reads a capital as its small letter where the two differ
        // only in size, as in P and C.
        let line = lines
            .iter()
            .find(|line| line.text.eq_ignore_ascii_case(title))
            .ok_or_else(|| self.failure(&format!("no {title} row"), name, &lines))?;
        // Posted clicks on the knob itself do not reach the switch, so aim
        // at the track: its middle when on (blurple), and right of the knob
        // when off (only the white knob shows).
        const KNOB_TO_TRACK: i32 = 26;
        // The knob's soft edge inside the track is neither colour.
        const GAP: i32 = 3;
        let mut found: Vec<Run> = Vec::new();
        for y in (line.y..line.bottom + 48).filter(|&y| y < capture.height) {
            let mut open: Option<Run> = None;
            for x in line.right + 60..capture.width - 40 {
                let [r, g, b] = capture.pixel(x, y);
                let blurple = b > 200 && r < 140 && g < 150;
                if !blurple && !(r > 225 && g > 225 && b > 225) {
                    continue;
                }
                match &mut open {
                    Some(run) if x - run.last <= GAP => {
                        run.last = x;
                        run.hits += 1;
                        run.on |= blurple;
                    }
                    _ => {
                        found.extend(open.take().filter(Run::solid));
                        open = Some(Run {
                            first: x,
                            last: x,
                            y,
                            hits: 1,
                            on: blurple,
                        });
                    }
                }
            }
            found.extend(open.filter(Run::solid));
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
    fn press(&self, label: &str, name: &str) -> Result {
        let wanted = loose(label);
        let (x, y) = self.wait_for(|text| loose(text) == wanted, &format!("the {label} button"), name)?.center();
        screen::click(self.window, x, y);
        Ok(())
    }

    /// Clicks Settings on the plugin titled `title`: the button at the
    /// foot of its card, under its name and the line about it.
    fn plugin_settings(&self, title: &str, name: &str) -> Result {
        let title = self.wait_for(|text| text.eq_ignore_ascii_case(title), &format!("{title} on the Plugins page"), name)?;
        let (_, lines) = self.read(name)?;
        let (x, y) = lines
            .iter()
            .filter(|line| {
                line.text == "Settings" && line.y > title.y && line.y - title.y < 200 && (line.x - title.x).abs() < 80
            })
            .min_by_key(|line| line.y)
            .ok_or_else(|| self.failure(&format!("no Settings button under {}", title.text), name, &lines))?
            .center();
        screen::click(self.window, x, y);
        Ok(())
    }

    /// Opens User Settings by clicking the gear in the user panel, at the
    /// window's bottom left.
    fn open_settings(&self) -> Result {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            screen::send_to_back(self.window);
            let capture = screen::capture(self.window)?;
            if let Some((x, y)) = find_gear(&capture) {
                screen::click(self.window, x, y);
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
fn loose(text: &str) -> String {
    text.chars().filter(|letter| !letter.is_whitespace()).map(|letter| letter.to_ascii_lowercase()).collect()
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
    (mean <= 12).then_some((best.1 + GEAR_SIZE / 2, best.2 + GEAR_SIZE / 2))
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
        phoenix,
    };

    ui.open_settings()?;
    ui.wait_for(
        |text| text == "ProtonnCord",
        "the ProtonnCord heading",
        "settings",
    )?;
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
    ui.toggle(title, "toggle-off")?;
    ui.expect(count(&['1', 'l', 'I']), "1 of 1 on", "enabled")?;
    ui.phoenix.wait_for_log(
        "[protoncord.diagnostics] active",
        2,
        Duration::from_secs(15),
    )?;
    println!("The plugin switch unloaded and reloaded the plugin live, with one click each.");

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
    ui.open("Plugins")?;
    ui.expect(
        |text| text == "Dropped Example",
        "the dropped plugin",
        "dropped-plugin",
    )?;
    ui.expect(
        |text| loose(text).contains("needsapproval"),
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
/// every bundled plugin installed (diagnostics and Translate switched on,
/// Secure Messaging not yet approved), the example themes, a theme with a
/// background image and a broken one.
/// Nothing is checked beyond each page appearing.
pub fn shots() -> Result {
    files::build()?;
    let home = files::test_home("shots")?;
    let plugins = files::root().join("native").join("plugins");
    for entry in fs::read_dir(&plugins).map_err(|error| error.to_string())?.flatten() {
        if entry.path().join("plugin.json").is_file() {
            let plugin = crate::install::install_plugin(&entry.path(), &home.join("plugins"))?;
            // Translate only acts on a right-click, and has the fullest page.
            let name = entry.file_name();
            phoenix::set_enabled(&plugin, name == "diagnostics" || name == "translate")?;
        }
    }
    let themes = home.join("themes");
    for name in ["aurora", "midnight-orchid"] {
        let installed = themes.join(name);
        fs::create_dir_all(&installed).map_err(|error| error.to_string())?;
        fs::copy(files::root().join("themes").join(name).join("theme.json"), installed.join("theme.json"))
            .map_err(|error| error.to_string())?;
    }
    for (name, manifest) in [
        (
            "sunset",
            r##"{ "name": "Sunset", "description": "A background image behind the default colours.", "colors": { "background-base-lowest": "#2a1020", "background-base-low": "#3a1830", "background-brand": "#ff7a59", "text-default": "#ffe9df" }, "background": { "image": "missing.png" } }"##,
        ),
        ("plain", r##"{ "name": "No Colours" }"##),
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
        phoenix,
    };
    fs::create_dir_all(&ui.captures).map_err(|error| error.to_string())?;
    ui.open_settings()?;
    ui.wait_for(|text| text == "ProtonnCord", "the ProtonnCord heading", "settings")?;
    ui.open("Plugins")?;
    ui.wait_for(|text| text.eq_ignore_ascii_case("ProtonCord Diagnostics"), "the Plugins page", "plugins")?;
    ui.open("Themes")?;
    ui.wait_for(|text| text == "Midnight Orchid", "the Themes page", "themes")?;
    ui.toggle("Midnight Orchid", "themes")?;
    thread::sleep(Duration::from_millis(900));
    ui.read("themes-on")?;
    ui.open("Plugins")?;
    ui.plugin_settings("ProtonCord Diagnostics", "plugins-themed")?;
    ui.press("Back", "plugin-settings")?;
    ui.plugin_settings("Translate", "plugins-back")?;
    ui.wait_for(|text| text == "Permissions", "Translate's page", "translate-settings")?;
    ui.press("Back", "translate-settings")?;
    ui.plugin_settings("Questify", "plugins-back")?;
    ui.wait_for(|text| text == "Back", "the page of a plugin that is off", "plugin-off")?;
    ui.press("Back", "plugin-off")?;
    // Nobody has approved Secure Messaging here: its switch asks first.
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page again", "plugins-back")?;
    ui.toggle("Secure Messaging", "plugins-back")?;
    ui.wait_for(|text| loose(text) == "turnon", "what Secure Messaging asks for", "plugin-review")?;
    ui.press("Not now", "plugin-review")?;
    ui.wait_for(|text| on_of(text).is_some(), "the Plugins page after declining", "plugins-declined")?;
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
    let ui = Ui { window, captures: home.join("captures"), phoenix };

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
    ui.wait_for(|text| text == "ProtonnCord", "the ProtonnCord heading", "settings")?;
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
