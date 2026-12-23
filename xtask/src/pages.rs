//! `pages`: the page of every bundled plugin, captured for looking at.

use crate::{
    catalogue,
    e2e::{Ui, loose, plugins_page},
    files::{self, Result},
    phoenix::{self, Phoenix},
    screen::{self, Capture},
};
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// Installed and left off: they play sounds on this PC, or show the
/// account on a device it is not on.
pub(crate) const LEFT_OFF: &[&str] = &["animalese", "jumpscare", "keyboard-sounds", "moyai", "platform-spoofer"];

/// Its page is about the account's key: with no account there is none to set.
const NEEDS_ACCOUNT: &str = "secure-messaging";

/// The few that are on while their pages are captured, none of which asks
/// Discord for anything: every plugin on at once would, on the account.
const ON: &[&str] = &["text-replace", "unit-converter", "custom-commands", "clear-urls", "write-upper-case", "tone-indicators"];

/// How wide a page is, with a little of what is beside it.
const PAGE: i32 = 740;

/// Every bundled plugin, as its folder, its ID and its name.
pub(crate) fn bundled() -> Result<Vec<(String, String, String)>> {
    let plugins = files::root().join("native").join("plugins");
    let mut found = Vec::new();
    for entry in fs::read_dir(&plugins).map_err(|error| error.to_string())?.flatten() {
        let Ok(manifest) = fs::read(entry.path().join("plugin.json")) else { continue };
        let manifest: serde_json::Value = serde_json::from_slice(&manifest).map_err(|error| error.to_string())?;
        let of = |key: &str| manifest[key].as_str().unwrap_or_default().to_owned();
        found.push((entry.file_name().to_string_lossy().into_owned(), of("id"), of("name")));
    }
    found.sort();
    Ok(found)
}

/// The host's features more than one plugin uses, as it names them: what
/// `without each` leaves out one at a time.
const SHARED: &[&str] = &[
    "Blocked messages", "Chat pane", "Composer button", "Gateway events", "Long messages", "Member list lines", "Message editor",
    "Message headers", "Message sending", "Navigation", "Presence", "Profiles", "Reactions", "Server roles", "Settings pages",
    "Slash commands", "Sound files", "Text spans", "Theme colours", "Translation",
];

/// `without`: starts every bundled plugin on a Phoenix whose `features` the
/// host leaves alone, all of them if none is named, or for `each` one at a
/// time, as after a Discord update that moved them. Each plugin must still
/// run with what is left, or say that it cannot without what is gone.
pub fn without(features: &[&str]) -> Result {
    files::build()?;
    let plugins = bundled()?;
    match features {
        [] => leave_out(&plugins, "all"),
        ["each"] => {
            let failed: Vec<String> = SHARED.iter().filter_map(|feature| leave_out(&plugins, feature).err()).collect();
            if failed.is_empty() { Ok(()) } else { Err(failed.join("\n")) }
        }
        some => leave_out(&plugins, &some.join(",")),
    }
}

fn leave_out(plugins: &[(String, String, String)], features: &str) -> Result {
    // The plugins' processes of the run before may be a moment in ending.
    let ended = Instant::now() + Duration::from_secs(30);
    let home = loop {
        match files::test_home("without") {
            Err(_) if Instant::now() < ended => thread::sleep(Duration::from_secs(1)),
            home => break home?,
        }
    };
    for (folder, ..) in plugins {
        catalogue::install_approved(&home, folder)?;
    }
    let phoenix = Phoenix::launch_signed_out(&home, &[("PROTONCORD_TEST_WITHOUT", features)])?;
    let deadline = Instant::now() + Duration::from_secs(150);
    loop {
        let log = phoenix.log();
        // By the ID in the manifest, which is not always the folder's name.
        let (mut missing, mut waiting) = (Vec::new(), Vec::new());
        for (_, id, name) in plugins {
            if log.contains(&format!("[{id}] Not available on this Discord build: ")) {
                waiting.push(name.as_str());
            } else if !log.contains(&format!("[{id}] active v")) {
                missing.push(name.as_str());
            }
        }
        if missing.is_empty() {
            let running = plugins.len() - waiting.len();
            println!("Without {features}: {running} plugins run, {} wait for an update: {}", waiting.len(), waiting.join(", "));
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("{} plugins neither run without {features} nor say so: {}", missing.len(), missing.join(", ")));
        }
        thread::sleep(Duration::from_secs(1));
    }
}

/// The settings among a page's `items`, as one line each: neither text,
/// which says how things stand, nor what a manifest leaves out.
fn settings(items: &serde_json::Value) -> Vec<String> {
    let row = |item: &serde_json::Value| {
        let mut item = item.as_object()?.clone();
        // What a button's line says may be how things stand, too.
        let button = item.get("kind").is_some_and(|kind| kind == "button");
        item.retain(|key, value| {
            let empty = value.is_null() || value == "" || value == false || (key == "chosen" && value == 0);
            !empty && key != "tag" && !(button && key == "subtitle")
        });
        (item.get("kind")? != "text").then(|| serde_json::Value::Object(item).to_string())
    };
    items.as_array().into_iter().flatten().filter_map(row).collect()
}

/// Rows that are there for what the plugin finds as it runs, by how their
/// IDs begin: no manifest can have them.
const FOUND: &[&str] = &["activity.", "copy.", "link_previews:", "previews:"];

/// How the page `plugin` shows when it first runs differs from the one its
/// manifest declares, which is shown until it has run.
fn drift(home: &Path, (folder, id, name): &(String, String, String)) -> Option<String> {
    let read = |path: std::path::PathBuf| serde_json::from_slice::<serde_json::Value>(&fs::read(path).ok()?).ok();
    let manifest = read(files::root().join("native").join("plugins").join(folder).join("plugin.json"))?;
    let shown = settings(&read(home.join("data").join(".pages").join(format!("{id}.json")))?["items"]);
    let declared = settings(&manifest["settings"]["items"]);
    let only = |these: &[String], those: &[String], what: &str| {
        let found = |row: &String| FOUND.iter().any(|start| row.contains(&format!("\"id\":\"{start}")));
        these.iter().filter(|row| !those.contains(row) && !found(row)).map(|row| format!("\n  {what} {row}")).collect::<String>()
    };
    let rows = only(&declared, &shown, "declares") + &only(&shown, &declared, "shows");
    (!rows.is_empty()).then(|| format!("{name}'s manifest is not its page:{rows}"))
}

/// The page alone: neither the sidebar nor the chat behind settings.
fn cut(capture: &Capture, left: i32) -> Capture {
    let (left, right) = (left.max(0), (left + PAGE).min(capture.width));
    let pixels = (0..capture.height)
        .flat_map(|y| {
            let row = (y * capture.width) as usize;
            &capture.pixels[(row + left as usize) * 4..(row + right as usize) * 4]
        })
        .copied()
        .collect();
    Capture { width: right - left, height: capture.height, pixels }
}

/// How much of two captures of the same size differs, from 0 to 1.
fn differs(a: &Capture, b: &Capture) -> f64 {
    let changed = a.pixels.chunks_exact(4).zip(b.pixels.chunks_exact(4)).filter(|(a, b)| a != b).count();
    changed as f64 / (a.pixels.len() / 4) as f64
}

/// Once the page `left` across has come to rest, what it looks like.
fn at_rest(ui: &Ui<'_>, left: i32) -> Result<Capture> {
    let mut last = cut(&screen::capture(ui.window)?, left);
    for _ in 0..12 {
        thread::sleep(Duration::from_millis(350));
        let now = cut(&screen::capture(ui.window)?, left);
        // A caret may blink.
        if differs(&last, &now) < 0.0002 {
            return Ok(now);
        }
        last = now;
    }
    Ok(last)
}

/// Captures the pages of the plugins in `only`, or of every one, each with
/// all it holds: `<folder>.bmp`, and `<folder>-2.bmp` and on for the rest
/// of one longer than the window. `manifests` checks instead that every
/// plugin first shows the page its manifest declares, which needs no
/// account.
pub fn run(only: &[&str]) -> Result {
    files::build()?;
    let home = files::test_home("pages")?;
    let (captured, only) = if only == ["manifests"] { (false, &[][..]) } else { (true, only) };
    let plugins = bundled()?;
    for name in only {
        if !plugins.iter().any(|(folder, ..)| folder == name) {
            return Err(format!("no bundled plugin called {name}"));
        }
    }
    let plugins: Vec<_> = plugins.into_iter().filter(|(folder, ..)| only.is_empty() || only.contains(&folder.as_str())).collect();
    for (folder, ..) in &plugins {
        catalogue::install_approved(&home, folder)?;
        let on = if captured { ON.contains(&folder.as_str()) } else { !LEFT_OFF.contains(&folder.as_str()) };
        if !on {
            let source = files::root().join("native").join("plugins").join(folder);
            phoenix::set_enabled(&crate::install::install_plugin(&source, &home.join("plugins"))?, false)?;
        }
    }
    if !captured {
        let phoenix = Phoenix::launch_signed_out(&home, &[])?;
        let on = plugins.iter().filter(|(folder, ..)| !LEFT_OFF.contains(&folder.as_str()));
        for (_, id, _) in on {
            phoenix.wait_for_log(&format!("[{id}] active v"), 1, Duration::from_secs(90))?;
        }
        thread::sleep(Duration::from_secs(5));
        let compared = plugins.iter().filter(|(folder, ..)| folder != NEEDS_ACCOUNT);
        let drifted: Vec<String> = compared.filter_map(|plugin| drift(&home, plugin)).collect();
        println!("{} of {} pages are not their manifests'", drifted.len(), plugins.len() - 1);
        return if drifted.is_empty() { Ok(()) } else { Err(drifted.join("\n")) };
    }
    let phoenix = Phoenix::launch(&home, &[])?;
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(60))?;
    screen::send_to_back(window);
    let ui = Ui { window, captures: home.join("captures"), phoenix: &phoenix };
    fs::create_dir_all(&ui.captures).map_err(|error| error.to_string())?;
    ui.open_settings()?;
    ui.group_in_view("at-start")?;
    ui.open("Plugins")?;
    let search = ui.wait_for(plugins_page, "the Plugins page", "at-plugins")?;
    // The tiles tell what each plugin's process was up to as it started.
    thread::sleep(Duration::from_secs(10));
    let (_, lines) = ui.read("at-plugins")?;
    let left = lines.iter().filter(|line| loose(&line.text) == "piugins" && line.y < 420).map(|line| line.x).max().ok_or("no page title")? - 20;
    let mut missed: Vec<String> = Vec::new();
    for (folder, _, name) in &plugins {
        if let Err(error) = one(&ui, &ui.captures, left, search.center(), folder, name) {
            missed.push(format!("{name}: {error}"));
        }
    }
    println!("{} pages in {}", plugins.len() - missed.len(), ui.captures.display());
    if missed.is_empty() { Ok(()) } else { Err(missed.join("\n")) }
}

fn one(ui: &Ui<'_>, captures: &Path, left: i32, search: (i32, i32), folder: &str, name: &str) -> Result {
    const VK_A: usize = 0x41;
    screen::click(ui.window, search.0, search.1);
    thread::sleep(Duration::from_millis(250));
    screen::press_with_control(ui.phoenix.pid, ui.window, VK_A, 0x1e)?;
    screen::type_text(ui.window, name);
    thread::sleep(Duration::from_millis(500));
    // The first tile, by its name, under the search.
    let mut tile = None;
    for _ in 0..10 {
        let (capture, mut lines) = ui.read("at-search")?;
        lines.extend(ui.read_closely(&capture)?);
        tile = lines
            .iter()
            .filter(|line| line.y > search.1 + 24 && (left..left + PAGE / 2).contains(&line.x))
            .filter(|line| loose(&line.text).starts_with(&loose(name)))
            .min_by_key(|line| line.y)
            .map(|line| line.center());
        if tile.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(300));
    }
    if ON.contains(&folder) {
        cut(&screen::capture(ui.window)?, left).save(&captures.join(format!("{folder}-tile.bmp")));
    }
    let Some((x, y)) = tile else { return Err(format!("its tile was not found; see at-search.bmp in {}", captures.display())) };
    screen::click(ui.window, x, y);
    thread::sleep(Duration::from_millis(500));
    let mut shown = at_rest(ui, left)?;
    shown.save(&captures.join(format!("{folder}.bmp")));
    // The rest of a page that goes on under the window's foot.
    for part in 2..=8 {
        let (x, y) = (left + PAGE / 2, shown.height / 2);
        screen::hover(ui.window, x, y);
        thread::sleep(Duration::from_millis(100));
        screen::scroll(ui.window, x, y, -7);
        thread::sleep(Duration::from_millis(400));
        let now = at_rest(ui, left)?;
        if differs(&shown, &now) < 0.01 {
            break;
        }
        now.save(&captures.join(format!("{folder}-{part}.bmp")));
        shown = now;
    }
    screen::mouse_history(ui.window, false);
    thread::sleep(Duration::from_millis(700));
    Ok(())
}
