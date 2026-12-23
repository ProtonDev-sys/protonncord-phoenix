//! `live-messaging`: a live round trip of the messaging API in the @Protonn
//! test DM, driven by the test-only plugin in `xtask/fixtures/messaging-check`
//! (never bundled). It sends a key announcement, an encrypted text and an
//! encrypted file, reads them back, decrypts both, then opens the DM by name
//! and reads the decrypted text on screen. Nothing is typed.

use crate::{
    files::{self, Result},
    install,
    phoenix::{Phoenix, set_enabled},
    screen,
};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use windows::Win32::Foundation::HWND;

pub(crate) const CONVERSATION: &str = "Protonn";

/// Whether OCR read `text` as the conversation's name. It sometimes reads
/// a space into a name, as "Proton n".
pub(crate) fn names_the_conversation(text: &str) -> bool {
    text.chars().filter(|c| !c.is_whitespace()).eq(CONVERSATION.chars())
}

/// Whether a line read from a capture holds the @Protonn message box's
/// placeholder, "Message @Protonn": OCR sometimes reads it without its space.
fn shows_placeholder(text: &str) -> bool {
    let squeezed: String = text.split_whitespace().collect::<String>().to_lowercase();
    squeezed.contains(&format!("message@{}", CONVERSATION.to_lowercase()))
}
const TAG: &str = "[protoncord.messaging-check] ";

/// The test DM's ID, which is the tester's own and so not in the source:
/// `PROTONCORD_LIVE_CHANNEL`, or the file `.protonncord\live-channel` in the
/// user's profile. The test plugin still checks that it is the DM with
/// @Protonn before touching it.
fn channel() -> Result<String> {
    let kept = std::env::var_os("USERPROFILE").map(|profile| PathBuf::from(profile).join(".protonncord").join("live-channel"));
    let id = match std::env::var("PROTONCORD_LIVE_CHANNEL") {
        Ok(id) => id,
        Err(_) => kept.as_ref().and_then(|path| fs::read_to_string(path).ok()).unwrap_or_default(),
    };
    let id = id.trim();
    if id.is_empty() || id.parse::<u64>().is_err() {
        return Err(format!(
            "which conversation is the test DM is not set: put its channel ID in PROTONCORD_LIVE_CHANNEL or in {}",
            kept.map_or_else(|| "live-channel in your profile's .protonncord folder".to_owned(), |path| path.display().to_string())
        ));
    }
    Ok(id.to_owned())
}

pub fn run() -> Result {
    let channel = channel()?;
    files::build()?;
    let home = files::test_home("live-messaging")?;
    let plugin = install::install_plugin(
        &files::root().join("xtask").join("fixtures").join("messaging-check"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    let phoenix = Phoenix::launch(&home, &[("PROTONCORD_LIVE_CHANNEL", &channel)])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);

    // The plugin runs the API round trip and logs each step.
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut printed = 0;
    let marker = loop {
        let log = phoenix.log();
        let steps: Vec<&str> = log.lines().filter_map(|l| l.split_once(TAG).map(|(_, s)| s)).collect();
        for step in &steps[printed.min(steps.len())..] {
            println!("  {step}");
        }
        printed = steps.len();
        if !alive(phoenix.pid) {
            return Err(format!(
                "the test Phoenix exited after: {}",
                steps.last().unwrap_or(&"startup")
            ));
        }
        if let Some(failure) = steps.iter().find(|s| s.starts_with("FAIL")) {
            return Err(format!("live messaging check: {failure}"));
        }
        if steps.contains(&"PASS") {
            break steps
                .iter()
                .find_map(|s| s.strip_prefix("reveal: registered "))
                .ok_or("no revealed marker")?
                .to_owned();
        }
        if Instant::now() > deadline {
            return Err("the live messaging check did not finish".into());
        }
        thread::sleep(Duration::from_millis(500));
    };

    // Phoenix replaces its startup window with the main one; let it settle.
    thread::sleep(Duration::from_secs(15));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    show_the_dm_list(window);
    // Open the conversation by its name in the DM list, never by position.
    let captures = home.join("captures");
    std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let home_view = screen::capture(window)?;
    let row = screen::read_text(&home_view)?
        .into_iter()
        // The DM list is the leftmost column: an open conversation may name
        // @Protonn further right, as a message's author.
        .filter(|line| in_the_dm_list(line, &home_view))
        .min_by_key(|line| line.x)
        .ok_or_else(|| format!("no \"{CONVERSATION}\" row in the DM list"))?;
    let (x, y) = row.center();
    screen::click(window, x, y);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        thread::sleep(Duration::from_secs(2));
        let opened = screen::capture(window)?;
        opened.save(&captures.join("conversation.png"));
        let lines = screen::read_text(&opened)?;
        if !lines.iter().any(|line| shows_placeholder(&line.text)) {
            return Err(format!("the open conversation is not @{CONVERSATION}"));
        }
        // OCR splits and drops characters; the run's timestamp is distinctive.
        let stamp = marker.rsplit(' ').next().unwrap_or(&marker);
        if lines.iter().any(|line| line.text.contains(stamp)) {
            println!("Decrypted text shown in the conversation: {marker}");
            println!("Screenshot: {}", captures.join("conversation.png").display());
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!(
                "the decrypted text never appeared on screen; see {}",
                captures.join("conversation.png").display()
            ));
        }
    }
}

/// The colour of the fixture's image.
fn is_image_colour(pixel: [u8; 3]) -> bool {
    pixel[0] > 230 && pixel[1] < 40 && pixel[2] > 230
}

/// The lowest block of the fixture's image colour in a capture, as
/// (left, top, right, bottom).
fn image_block(capture: &screen::Capture) -> Option<(i32, i32, i32, i32)> {
    let row = |y: i32| {
        let xs: Vec<i32> = (0..capture.width).filter(|&x| is_image_colour(capture.pixel(x, y))).collect();
        (xs.len() >= 40).then(|| (xs[0], xs[xs.len() - 1]))
    };
    let bottom = (0..capture.height).rev().find(|&y| row(y).is_some())?;
    let top = (0..=bottom).rev().take_while(|&y| row(y).is_some()).last()?;
    let (left, right) = row((top + bottom) / 2)?;
    Some((left, top, right, bottom))
}

/// Whether a pixel is the green of a band's bar: `status-positive`, which
/// every bundled theme and Phoenix's own keep green.
fn is_band_green(pixel: [u8; 3]) -> bool {
    let [red, green, blue] = pixel.map(i32::from);
    green >= 110 && green - red >= 40 && green - blue >= 20
}

/// The column of a band's bar left of the image at `left`, drawn down at
/// least the image's height (`top` to `bottom`), if there is one.
fn band_bar(capture: &screen::Capture, (left, top, _, bottom): (i32, i32, i32, i32)) -> Option<i32> {
    (0..left).rev().find(|&x| (top..=bottom).all(|y| is_band_green(capture.pixel(x, y))))
}

/// `live-image`: draws every envelope already in the @Protonn test DM as one
/// plain image (nothing is sent) in the green band of an opened message,
/// checks the band's bar is drawn beside it and that the item the
/// projection adds to the row's menu reaches the plugin, clicks it and checks that
/// Phoenix shows it in its own media viewer instead of handing its URL to
/// the shell. The host's open probe refuses shell opens, so no browser can
/// start.
pub fn image() -> Result {
    let channel = channel()?;
    files::build()?;
    let home = files::test_home("live-image")?;
    let plugin = install::install_plugin(
        &files::root().join("xtask").join("fixtures").join("messaging-check"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    let phoenix = Phoenix::launch(&home, &[("PROTONCORD_LIVE_CHANNEL", &channel), ("PROTONCORD_LIVE_PROJECT_IMAGE", "1"), ("PROTONCORD_PROBE_OPEN", "1")])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    phoenix.wait_for_log("image projector registered", 1, Duration::from_secs(60))?;

    // Phoenix replaces its startup window with the main one; let it settle.
    thread::sleep(Duration::from_secs(15));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    let captures = home.join("captures");
    std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    show_the_dm_list(window);
    // Open the conversation by its name in the DM list, never by position.
    let home_view = screen::capture(window)?;
    home_view.save(&captures.join("image-home.bmp"));
    let row = screen::read_text(&home_view)?
        .into_iter()
        // The DM list is the leftmost column: an open conversation may name
        // @Protonn further right, as a message's author.
        .filter(|line| in_the_dm_list(line, &home_view))
        .min_by_key(|line| line.x)
        .ok_or_else(|| {
            format!(
                "no \"{CONVERSATION}\" row in the DM list; see {}",
                captures.join("image-home.bmp").display()
            )
        })?;
    let (x, y) = row.center();
    screen::click(window, x, y);
    let deadline = Instant::now() + Duration::from_secs(40);
    let (before, block) = loop {
        thread::sleep(Duration::from_secs(2));
        let opened = screen::capture(window)?;
        opened.save(&captures.join("image-before.bmp"));
        if !screen::read_text(&opened)?.iter().any(|line| shows_placeholder(&line.text)) {
            return Err(format!("the open conversation is not @{CONVERSATION}"));
        }
        if let Some(block) = image_block(&opened) {
            break (opened, block);
        }
        if Instant::now() > deadline {
            return Err(format!(
                "no projected image appeared; see {}",
                captures.join("image-before.bmp").display()
            ));
        }
    };
    let (left, top, right, bottom) = block;
    println!("Image drawn at {left},{top}..{right},{bottom} of {}x{}", before.width, before.height);
    let Some(bar) = band_bar(&before, block) else {
        return Err(format!(
            "the projected row has no green band beside its image; see {}",
            captures.join("image-before.bmp").display()
        ));
    };
    println!("The row's band bar is drawn at x={bar}");
    // The row's menu, opened beside the image, has the projection's item;
    // a click on it reaches the plugin.
    let beside = ((right + 120).min(before.width - 40), (top + bottom) / 2);
    screen::right_click(window, beside.0, beside.1);
    thread::sleep(Duration::from_millis(1200));
    let menu = screen::capture(window)?;
    menu.save(&captures.join("image-menu.bmp"));
    let item = screen::read_text(&menu)?.into_iter().find(|line| line.text.contains("Live row item")).ok_or_else(|| {
        format!(
            "the projected row's menu has no \"Live row item\"; see {}",
            captures.join("image-menu.bmp").display()
        )
    })?;
    let (x, y) = item.center();
    screen::click(window, x, y);
    phoenix.wait_for_log("row item clicked: live-row-item 1", 1, Duration::from_secs(10))?;
    println!("The row's menu item reached the plugin");
    thread::sleep(Duration::from_secs(1));
    let log_before = phoenix.log().lines().count();
    screen::click(window, (left + right) / 2, (top + bottom) / 2);
    thread::sleep(Duration::from_secs(4));
    let after = screen::capture(window)?;
    after.save(&captures.join("image-after.bmp"));
    let log = phoenix.log();
    for line in log.lines().skip(log_before) {
        println!("  {line}");
    }
    let shown = image_block(&after);
    println!("After the click the image is at {shown:?}");
    for line in screen::read_text(&after)? {
        println!("  text {} {} {:?}", line.x, line.y, line.text);
    }
    println!("Screenshots: {}", captures.display());
    if log.contains("shell open refused") {
        return Err("the click handed the image to the shell instead of the media viewer".into());
    }
    // The viewer dims the conversation and draws the image again in the
    // middle of the window, so the lowest block of its colour moves there.
    let Some((shown_left, shown_top, shown_right, shown_bottom)) = shown else {
        return Err("the image is no longer drawn after the click".into());
    };
    if (shown_top - top).abs() < 40 {
        return Err("the click did not open the media viewer: the image did not move".into());
    }
    let centre = ((shown_left + shown_right) / 2, (shown_top + shown_bottom) / 2);
    if (centre.0 - after.width / 2).abs() > after.width / 8 || (centre.1 - after.height / 2).abs() > after.height / 8 {
        return Err(format!("the image moved to {centre:?}, not the middle of the media viewer"));
    }
    println!("The media viewer shows the image at {centre:?}");
    Ok(())
}

#[cfg(test)]
mod band_tests {
    use super::*;

    #[test]
    fn the_bar_green_is_told_from_the_image_and_greys() {
        assert!(is_band_green([0x23, 0xa5, 0x5a]), "Discord's status-positive");
        assert!(is_band_green([0x3d, 0x9e, 0x60]), "a theme's");
        assert!(!is_band_green([0xff, 0x00, 0xff]), "the fixture's image");
        assert!(!is_band_green([0x31, 0x33, 0x38]), "a dark surface");
        assert!(!is_band_green([0x40, 0x60, 0x50]), "a 7% tint is not the bar");
    }

    #[test]
    fn the_placeholder_is_read_with_or_without_its_space() {
        let placeholder = format!("Message @{CONVERSATION}");
        assert!(shows_placeholder(&placeholder));
        assert!(shows_placeholder(&placeholder.replace(' ', "")));
        assert!(shows_placeholder(&format!("+ {placeholder}")));
        assert!(!shows_placeholder("Message @someone"));
        assert!(!shows_placeholder(CONVERSATION));
    }
}

/// The fixture's steps in the log so far.
fn steps(log: &str) -> Vec<&str> {
    log.lines().filter_map(|line| line.split_once(TAG).map(|(_, step)| step)).collect()
}

/// Waits for a step of the fixture that starts with `prefix` and returns
/// the rest of it. A failed step or an ended Phoenix ends the wait.
fn wait_for_step(phoenix: &Phoenix, prefix: &str, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    loop {
        let log = phoenix.log();
        let steps = steps(&log);
        if let Some(failure) = steps.iter().find(|step| step.starts_with("FAIL")) {
            return Err(format!("live edit check: {failure}"));
        }
        if let Some(rest) = steps.iter().find_map(|step| step.strip_prefix(prefix)) {
            return Ok(rest.to_owned());
        }
        if !alive(phoenix.pid) {
            let ended = log.lines().rev().find(|line| line.contains("[probe]")).unwrap_or("no reason logged");
            return Err(format!("the test Phoenix exited before {prefix:?}: {ended}"));
        }
        if Instant::now() > deadline {
            return Err(format!("the live edit check never reached {prefix:?}"));
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// `live-edit`: the fixture posts one encrypted text in the @Protonn test
/// DM; this opens that message's editor with the Up arrow, checks that it
/// holds the text and not the envelope, adds a word and saves. The fixture
/// then reads the message back and checks that it is a new envelope of the
/// edited text. The host's send probe ends the test Phoenix at any message
/// or typing indicator for another conversation.
///
/// Development aid: `PROTONCORD_LIVE_EDIT=no-open` leaves the fixture's
/// opening hook out, which this must report as a failure, and `no-editor`
/// registers no editor: the edit must then be refused and the message stay
/// as it was.
pub fn edit() -> Result {
    let channel = channel()?;
    files::build()?;
    let home = files::test_home("live-edit")?;
    let plugin = install::install_plugin(
        &files::root().join("xtask").join("fixtures").join("messaging-check"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    let mode = std::env::var("PROTONCORD_LIVE_EDIT").unwrap_or_else(|_| "on".to_owned());
    let phoenix = Phoenix::launch(
        &home,
        &[
            ("PROTONCORD_LIVE_CHANNEL", &channel),
            ("PROTONCORD_LIVE_EDIT", &mode),
            ("PROTONCORD_PROBE_SEND", "1"),
            ("PROTONCORD_PROBE_CHANNEL", &channel),
            ("PROTONCORD_PROBE_LET_EDIT", "1"),
        ],
    )?;
    println!("Started Phoenix PID {}", phoenix.pid);
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    let marker = wait_for_step(&phoenix, "edit: posted ", Duration::from_secs(180))?;
    println!("Posted an encrypted message: {marker}");

    // Phoenix replaces its startup window with the main one; let it settle.
    thread::sleep(Duration::from_secs(15));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    let captures = home.join("captures");
    std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    show_the_dm_list(window);
    // Open the conversation by its name in the DM list, never by position.
    let home_view = screen::capture(window)?;
    let row = screen::read_text(&home_view)?
        .into_iter()
        // The DM list is the leftmost column: an open conversation may name
        // @Protonn further right, as a message's author.
        .filter(|line| in_the_dm_list(line, &home_view))
        .min_by_key(|line| line.x)
        .ok_or_else(|| format!("no \"{CONVERSATION}\" row in the DM list"))?;
    let (x, y) = row.center();
    // Opening a conversation focuses its message box.
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(5));
    let opened = screen::capture(window)?;
    opened.save(&captures.join("edit-opened.bmp"));
    if !screen::read_text(&opened)?.iter().any(|line| shows_placeholder(&line.text)) {
        return Err(format!("the open conversation is not @{CONVERSATION}; nothing was typed"));
    }
    // A draft would keep the Up arrow in the message box.
    screen::press_backspace(window, 120);
    thread::sleep(Duration::from_millis(500));
    screen::press_up(window);
    thread::sleep(Duration::from_secs(2));
    let editing = screen::capture(window)?;
    editing.save(&captures.join("edit-editing.bmp"));
    let lines = screen::read_text(&editing)?;
    // "escape to cancel • enter to save", under the editor.
    if !lines.iter().any(|line| line.text.contains("to cancel") || line.text.contains("to save")) {
        return Err(format!(
            "the message's editor did not open; see {}",
            captures.join("edit-editing.bmp").display()
        ));
    }
    // The message itself is drawn as its envelope: nothing reveals it here.
    // Only an editor holding the text shows the marker's words.
    let words = marker.rsplit_once(' ').map_or(marker.as_str(), |(words, _)| words);
    let shows_text = lines.iter().any(|line| line.text.contains(words));
    println!("The editor holds {}", if shows_text { "the message's text" } else { "the envelope" });
    if mode == "no-editor" {
        if shows_text {
            return Err("the editor holds the text without a plugin to open it".into());
        }
    } else if !shows_text {
        return Err(format!(
            "the editor holds the envelope, not the message's text; see {}",
            captures.join("edit-editing.bmp").display()
        ));
    }
    screen::type_text(window, " edited");
    thread::sleep(Duration::from_millis(800));
    screen::capture(window)?.save(&captures.join("edit-typed.bmp"));
    screen::press_enter(window);

    if mode == "no-editor" {
        phoenix.wait_for_log("refused a plaintext edit in a protected conversation", 1, Duration::from_secs(30))?;
        // The fixture reads the message back every two seconds.
        let unchanged = |log: &str| steps(log).iter().filter(|step| **step == "edit: message unchanged").count();
        let seen = unchanged(&phoenix.log());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let log = phoenix.log();
            if let Some(failure) = steps(&log).iter().find(|step| step.starts_with("FAIL")) {
                return Err(format!("live edit check: {failure}"));
            }
            if unchanged(&log) >= seen + 2 {
                break;
            }
            if Instant::now() > deadline {
                return Err("the fixture stopped watching the message".into());
            }
            thread::sleep(Duration::from_millis(500));
        }
        println!("Without an editor the edit was refused and the message stayed as it was");
        return Ok(());
    }
    let saved = wait_for_step(&phoenix, "edit: the message holds the sealed edit", Duration::from_secs(60));
    let log = phoenix.log();
    for line in log.lines().filter(|line| ["[send]", "[editing]", "[probe] ERROR"].iter().any(|tag| line.contains(tag))) {
        println!("  {line}");
    }
    saved?;
    if !log.contains("opened an encrypted message for editing") {
        return Err("the host never logged opening the message for editing".into());
    }
    println!("The edit was saved as a new envelope of \"{marker} edited\"");
    println!("Screenshots: {}", captures.display());
    Ok(())
}

/// `live-reply`: the fixture posts one encrypted text in the @Protonn test
/// DM and shows it only as a row of its own ("reply target …"), which a
/// reply may not quote. This replies to it from its menu, and the fixture
/// checks the reply left sealed. Until the fixture opens the message for
/// real, the reply's header must not show its text, and Copy Text on it
/// copies its envelope. Once it is opened, the reply's header shows its
/// text without anything else being done, and Copy Text copies the text.
/// The host's send probe ends the test Phoenix at any message or typing
/// indicator for another conversation.
pub fn reply() -> Result {
    let channel = channel()?;
    files::build()?;
    let home = files::test_home("live-reply")?;
    let plugin = install::install_plugin(
        &files::root().join("xtask").join("fixtures").join("messaging-check"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    let phoenix = Phoenix::launch(
        &home,
        &[
            ("PROTONCORD_LIVE_CHANNEL", &channel),
            ("PROTONCORD_LIVE_REPLY", "1"),
            // The reply is sent from the composer: the trace probe lets it
            // go and ends the process before anything for another
            // conversation leaves.
            ("PROTONCORD_PROBE_TRACE", "1"),
            ("PROTONCORD_PROBE_CHANNEL", &channel),
        ],
    )?;
    println!("Started Phoenix PID {}", phoenix.pid);
    let marker = wait_for_step(&phoenix, "reply: posted ", Duration::from_secs(180))?;
    println!("Posted an encrypted message: {marker}");
    let stamp = marker.rsplit(' ').next().unwrap_or_default().to_owned();
    // OCR reads small text less surely: the end of the stamp is enough.
    let tail = stamp[stamp.len().saturating_sub(6)..].to_owned();
    let captures = home.join("captures");
    std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let (window, _) = open_conversation(&phoenix, &captures, "reply")?;
    let read = |name: &str| -> Result<Vec<screen::Line>> {
        let capture = screen::capture(window)?;
        capture.save(&captures.join(format!("{name}.bmp")));
        screen::read_text(&capture)
    };
    let is_target = |line: &screen::Line| line.text.contains("target") && line.text.contains(&tail);
    let quotes = |line: &screen::Line| line.text.contains("check") && line.text.contains(&tail);
    let is_answer = |line: &screen::Line| line.text.contains("reply to") && line.text.contains(&tail);

    let deadline = Instant::now() + Duration::from_secs(30);
    let target = loop {
        if let Some(line) = read("reply-target")?.into_iter().find(is_target) {
            break line;
        }
        if Instant::now() > deadline {
            return Err(format!(
                "the posted message is not shown as \"reply target {stamp}\"; see {}",
                captures.join("reply-target.bmp").display()
            ));
        }
        thread::sleep(Duration::from_secs(2));
    };

    let _saved = crate::clipboard::Saved::take();
    crate::clipboard::empty();
    crate::catalogue::click_in_menu(window, &captures, "reply-copy-unopened", target.center(), Some("Reply"), "Copy Text")?;
    let copied = crate::clipboard::text().unwrap_or_default();
    if !copied.starts_with("PCEM3:") {
        return Err(format!(
            "Copy Text on a message not opened copied {:?}, not its envelope",
            copied.chars().take(40).collect::<String>()
        ));
    }
    println!("Copy Text on the message not opened copied its envelope");

    crate::catalogue::click_in_menu(window, &captures, "reply-start", target.center(), Some("Copy Text"), "Reply")?;
    thread::sleep(Duration::from_secs(1));
    let answer = format!("reply to {stamp}");
    screen::type_text(window, &answer);
    thread::sleep(Duration::from_millis(800));
    screen::capture(window)?.save(&captures.join("reply-typed.bmp"));
    screen::press_enter(window);
    let sealed = wait_for_step(&phoenix, "reply: sealed: ", Duration::from_secs(120))?;
    if sealed != answer {
        return Err(format!("the reply was sealed as {sealed:?}, not {answer:?}"));
    }
    println!("The reply left sealed");

    // The fixture opens the quoted message some seconds after the reply.
    thread::sleep(Duration::from_secs(4));
    let before = read("reply-before")?;
    let answered = before.iter().filter(|line| is_answer(line)).max_by_key(|line| line.y).ok_or_else(|| {
        format!("the reply is not shown; see {}", captures.join("reply-before.bmp").display())
    })?;
    if let Some(shown) = before.iter().find(|line| quotes(line)) {
        return Err(format!("the message's text shows before it was opened: {:?}", shown.text));
    }
    println!("Before the message was opened, nothing showed its text (the reply is at y={})", answered.y);

    wait_for_step(&phoenix, "reply: the quoted message is opened", Duration::from_secs(60))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let (opened, header) = loop {
        thread::sleep(Duration::from_secs(2));
        let lines = read("reply-after")?;
        let answered = lines.iter().filter(|line| is_answer(line)).max_by_key(|line| line.y).cloned();
        // The message's own row, then the reply's header, above the reply.
        let mut quoting: Vec<&screen::Line> =
            lines.iter().filter(|line| quotes(line) && answered.as_ref().is_some_and(|answer| line.y < answer.y)).collect();
        quoting.sort_by_key(|line| line.y);
        if let [opened, .., header] = quoting[..] {
            break (opened.clone(), header.clone());
        }
        if Instant::now() > deadline {
            // Only what lies between the message and the reply: the rest of
            // the window is the account's own conversations and servers.
            let read: Vec<&str> = match (quoting.first(), &answered) {
                (Some(first), Some(answer)) => lines
                    .iter()
                    .filter(|line| line.y >= first.y && line.y <= answer.y)
                    .map(|line| line.text.as_str())
                    .collect(),
                _ => Vec::new(),
            };
            return Err(format!(
                "the reply's header does not show the opened message's text; see {} (between the message and the reply: {read:?})",
                captures.join("reply-after.bmp").display()
            ));
        }
    };
    println!("The reply's header shows {:?}, under the message's own {:?}", header.text, opened.text);

    crate::clipboard::empty();
    crate::catalogue::click_in_menu(window, &captures, "reply-copy-opened", opened.center(), Some("Reply"), "Copy Text")?;
    let copied = crate::clipboard::text().unwrap_or_default();
    if copied != marker {
        return Err(format!(
            "Copy Text on the opened message copied {:?}, not {marker:?}",
            copied.chars().take(60).collect::<String>()
        ));
    }
    println!("Copy Text on the opened message copied its text");
    wait_for_step(&phoenix, "PASS", Duration::from_secs(10))?;
    println!("Screenshots: {}", captures.display());
    Ok(())
}

/// The fixture's checksum of a file.
fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

/// An uncompressed PNG of one colour.
pub(crate) fn solid_png(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
            }
        }
        !crc
    }
    fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        let sum = crc(&png[start..]);
        png.extend_from_slice(&sum.to_be_bytes());
    }
    let mut raw = Vec::new();
    for _ in 0..height {
        raw.push(0);
        for _ in 0..width {
            raw.extend_from_slice(&color);
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xFFFF).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
}

/// `live-attach`: the fixture protects the @Protonn test DM with a
/// throwaway key; this sends a line, then a text file and an image with a
/// line each, from Phoenix's own message box, as a user does. The fixture
/// reads each message back from Discord: it must be an envelope, and its
/// files the sealed bundle of the file that was attached.
pub fn attach() -> Result {
    sealed_sends("live-attach", attach_steps)
}

/// `cargo xtask live-forward`: forwards a message and a message with a file
/// into the protected test DM from Phoenix's forward dialog, and has the
/// test plugin read back what arrived: a new envelope holding a copy, with
/// its file sealed again, and no forward of Discord's.
pub fn forward() -> Result {
    sealed_sends("live-forward", forward_steps)
}

/// Starts a Phoenix whose test plugin protects the test DM and reads back
/// what the account posts there, and runs `steps` in it. That Phoenix ends
/// itself before a message for any other conversation can leave.
fn sealed_sends(name: &str, steps: fn(&Phoenix, &Path) -> Result) -> Result {
    let channel = channel()?;
    files::build()?;
    let home = files::test_home(name)?;
    let plugin = install::install_plugin(
        &files::root().join("xtask").join("fixtures").join("messaging-check"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    let environment = [
        ("PROTONCORD_LIVE_CHANNEL", channel.as_str()),
        ("PROTONCORD_LIVE_ATTACH", "1"),
        ("PROTONCORD_PROBE_TRACE", "1"),
        ("PROTONCORD_PROBE_CHANNEL", channel.as_str()),
    ];
    let phoenix = Phoenix::launch(&home, &environment)?;
    println!("Started Phoenix PID {}", phoenix.pid);
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    wait_for_step(&phoenix, "attach: ready", Duration::from_secs(180))?;
    let captures = home.join("captures");
    std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let result = steps(&phoenix, &captures);
    // The trace names the conversation in each route; it is not printed.
    let shown = if std::env::var_os("PROTONCORD_PROBE_TRACE").is_some() { "[trace]" } else { "[probe]" };
    for line in phoenix.log().lines().filter(|line| ["[send]", "[drafts]", "[probe]", shown, "FAIL"].iter().any(|tag| line.contains(tag))) {
        println!("  {}", line.replace(&channel, "<the test DM>"));
    }
    println!("Screenshots: {}", captures.display());
    result
}

/// What the host logs when a message waited for its plugins before its
/// request was first polled, while Discord's thread went on.
const WAITED: &str = "for its plugins, off Discord's thread";

/// How many times Phoenix's own log says, in what it wrote past `from`,
/// that a task kept Discord's thread for long.
fn long_polls(from: u64) -> usize {
    let Ok(log) = crate::phoenix::test_data().map(|data| data.join("logs").join("libdiscord.log")) else { return 0 };
    let written = fs::read(log).unwrap_or_default();
    // The log starts again when it is full.
    String::from_utf8_lossy(written.get(from as usize..).unwrap_or(&written)).lines().filter(|line| line.contains("poll ran long")).count()
}

/// How much Phoenix's own log holds now.
fn phoenix_log_size() -> u64 {
    crate::phoenix::test_data().ok().and_then(|data| fs::metadata(data.join("logs").join("libdiscord.log")).ok()).map_or(0, |file| file.len())
}

fn attach_steps(phoenix: &Phoenix, captures: &Path) -> Result {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let before = phoenix_log_size();
    let (line, _) = crate::catalogue::send_a_line(phoenix, captures, "attach-text", "attach text check")?;
    wait_for_step(phoenix, &format!("attach: text envelope {line}"), Duration::from_secs(60))?;
    println!("A typed line left as an envelope: {line}");
    // It was sealed before its request started, not in the request's poll,
    // where all of Discord waits for the plugin.
    if !phoenix.log().contains(WAITED) {
        return Err("the typed line was sealed in its request's poll, with Discord's thread waiting".into());
    }
    println!("It was sealed off Discord's thread; Phoenix logged {} long polls meanwhile", long_polls(before));

    let text = format!("ProtonnCord attach check {stamp}\n").repeat(40).into_bytes();
    let name = format!("attach-{stamp}.txt");
    let (line, _) = crate::catalogue::send_a_file(phoenix, captures, "attach-file", &name, &text, "attach file check")?;
    let files = wait_for_step(phoenix, &format!("attach: sealed {line} | "), Duration::from_secs(90))?;
    let expected = format!("{name}:text/plain:{}:{:016x}", text.len(), checksum(&text));
    if !files.starts_with(&format!("{name}:")) || !files.ends_with(&format!(":{}:{:016x}", text.len(), checksum(&text))) {
        return Err(format!("the sealed file is {files}, not {expected}"));
    }
    println!("A text file and its line left sealed: {files}");

    // Phoenix may convert an image before it uploads it.
    let image = solid_png(320, 200, [255, 0, 255]);
    let name = format!("attach-{stamp}.png");
    let (line, _) = crate::catalogue::send_a_file(phoenix, captures, "attach-image", &name, &image, "attach image check")?;
    let files = wait_for_step(phoenix, &format!("attach: sealed {line} | "), Duration::from_secs(90))?;
    if !files.starts_with(&format!("{name}:image/")) {
        return Err(format!("the sealed image is {files}, not {name} as an image"));
    }
    println!("An image and its line left sealed: {files}");
    Ok(())
}

fn forward_steps(phoenix: &Phoenix, captures: &Path) -> Result {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let (line, _) = crate::catalogue::send_a_line(phoenix, captures, "forward-text", "forward text check")?;
    wait_for_step(phoenix, &format!("attach: text envelope {line}"), Duration::from_secs(60))?;
    crate::catalogue::forward_a_shown_line(phoenix, captures, "forward-text", &line)?;
    wait_for_step(phoenix, &format!("attach: text envelope forwarded copy {line}"), Duration::from_secs(90))?;
    println!("A forwarded line arrived as an encrypted copy: {line}");

    let text = format!("ProtonnCord forward check {stamp}\n").repeat(40).into_bytes();
    let name = format!("forward-{stamp}.txt");
    let (line, _) = crate::catalogue::send_a_file(phoenix, captures, "forward-file", &name, &text, "forward file check")?;
    wait_for_step(phoenix, &format!("attach: sealed {line} | "), Duration::from_secs(90))?;
    crate::catalogue::forward_a_shown_line(phoenix, captures, "forward-file", &line)?;
    let files = wait_for_step(phoenix, &format!("attach: sealed forwarded copy {line} | "), Duration::from_secs(120))?;
    let expected = format!("{name}:text/plain:{}:{:016x}", text.len(), checksum(&text));
    if files != expected {
        return Err(format!("the forwarded file is {files}, not {expected}"));
    }
    println!("A forwarded message's file arrived sealed again: {files}");
    Ok(())
}

/// Whether process `pid` is still running.
fn alive(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: a query-only handle, closed before returning.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0;
        let running = GetExitCodeProcess(process, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(process);
        running
    }
}

/// The buttons at the end of the composer's row, as the left and right
/// edge of each from the left: runs of columns that are not the row's own
/// colour, `around` the row's middle and right of `from`.
fn composer_buttons(capture: &screen::Capture, from: i32, around: i32) -> Vec<(i32, i32)> {
    /// A button's picture is about this tall, and no two are nearer.
    const HALF: i32 = 9;
    const APART: i32 = 8;
    let differs = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).any(|(a, b)| a.abs_diff(b) > 40);
    let (top, bottom) = ((around - HALF).max(0), (around + HALF).min(capture.height - 1));
    let drawn = |x: i32| {
        // The row's colour in this column is what is above the picture.
        let ground = capture.pixel(x, top);
        (top..=bottom).any(|y| differs(capture.pixel(x, y), ground))
    };
    // The message box ends where its colour does, above the pictures: a
    // wide window has the other person's profile right of it, which is
    // not the composer's.
    let above = (around - 2 * HALF).max(0);
    let edge = |x: i32| x > 0 && capture.pixel(x, above).iter().zip(capture.pixel(x - 1, above)).any(|(a, b)| a.abs_diff(b) > 12);
    let mut buttons: Vec<(i32, i32)> = Vec::new();
    for x in from.max(0)..capture.width {
        if edge(x) {
            break;
        }
        if !drawn(x) {
            continue;
        }
        match buttons.last_mut() {
            Some((_, right)) if x - *right <= APART => *right = x,
            _ => buttons.push((x, x)),
        }
    }
    buttons
}

/// How bright an area of a capture is, on average: 0 to 255.
fn brightness(capture: &screen::Capture, (left, top, right, bottom): (i32, i32, i32, i32)) -> f64 {
    let mut sum = 0u64;
    for y in top..bottom {
        for x in left..right {
            sum += capture.pixel(x, y).iter().map(|&part| u64::from(part)).sum::<u64>();
        }
    }
    sum as f64 / (3 * (right - left).max(1) * (bottom - top).max(1)) as f64
}

/// The share of an area's pixels that two captures show differently.
pub(crate) fn changed(a: &screen::Capture, b: &screen::Capture, (left, top, right, bottom): (i32, i32, i32, i32)) -> f64 {
    let mut differ = 0u32;
    for y in top..bottom {
        for x in left..right {
            let (a, b) = (a.pixel(x, y), b.pixel(x, y));
            differ += u32::from(a.iter().zip(b).any(|(a, b)| a.abs_diff(b) > 24));
        }
    }
    f64::from(differ) / f64::from(((right - left) * (bottom - top)).max(1))
}

/// The side of the squares [`lively`] marks.
const SQUARE: i32 = 32;

/// The squares of `area` in which anything changed from `a` to `b`, and
/// those around them: an animated picture changes other pixels at its edge
/// in each frame. By their column and row from the area's corner.
fn lively(a: &screen::Capture, b: &screen::Capture, (left, top, right, bottom): (i32, i32, i32, i32)) -> HashSet<(i32, i32)> {
    let mut squares = HashSet::new();
    for y in top..bottom {
        for x in left..right {
            if a.pixel(x, y).iter().zip(b.pixel(x, y)).any(|(a, b)| a.abs_diff(b) > 24) {
                let (column, row) = ((x - left) / SQUARE, (y - top) / SQUARE);
                for (dx, dy) in (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (dx, dy))) {
                    squares.insert((column + dx, row + dy));
                }
            }
        }
    }
    squares
}

/// [`changed`] outside the squares `skip` marks, and the share of `area`
/// they cover.
fn changed_except(
    a: &screen::Capture,
    b: &screen::Capture,
    (left, top, right, bottom): (i32, i32, i32, i32),
    skip: &HashSet<(i32, i32)>,
) -> (f64, f64) {
    let (mut differ, mut counted, mut skipped) = (0u32, 0u32, 0u32);
    for y in top..bottom {
        for x in left..right {
            if skip.contains(&((x - left) / SQUARE, (y - top) / SQUARE)) {
                skipped += 1;
                continue;
            }
            counted += 1;
            differ += u32::from(a.pixel(x, y).iter().zip(b.pixel(x, y)).any(|(a, b)| a.abs_diff(b) > 24));
        }
    }
    (
        f64::from(differ) / f64::from(counted.max(1)),
        f64::from(skipped) / f64::from((counted + skipped).max(1)),
    )
}

/// Whether `line` is the empty message box of the @Protonn conversation.
/// In a small window OCR reads the name's capital as a small letter, and
/// may run the words together.
fn is_message_box(line: &screen::Line) -> bool {
    let squeezed = |text: &str| text.chars().filter(|ch| !ch.is_whitespace()).collect::<String>().to_lowercase();
    squeezed(&line.text).contains(&squeezed(&format!("message @{CONVERSATION}")))
}

/// The message box of the open @Protonn conversation in `capture`, and the
/// middle of the lock: the last button in the composer's row.
pub(crate) fn lock(capture: &screen::Capture) -> Result<(screen::Line, i32)> {
    let (field, buttons) = composer_row(capture)?;
    let &(left, right) = buttons.last().ok_or("no buttons in the composer's row")?;
    Ok((field, (left + right) / 2))
}

/// The @Protonn message box's placeholder and the buttons right of it,
/// from left to right: the gift, GIF, sticker, emoji and apps buttons, then
/// any plugin's.
pub(crate) fn composer_row(capture: &screen::Capture) -> Result<(screen::Line, Vec<(i32, i32)>)> {
    let lines = screen::read_text(capture)?;
    let field = lines.iter().find(|line| is_message_box(line)).cloned().ok_or_else(|| {
        let foot: Vec<&str> = lines
            .iter()
            .filter(|line| line.y > capture.height * 3 / 4)
            .map(|line| line.text.as_str())
            .collect();
        format!("the open conversation is not @{CONVERSATION}: the foot of the window reads {foot:?}")
    })?;
    let buttons = composer_buttons(capture, field.right + 20, field.center().1);
    Ok((field, buttons))
}

/// Phoenix opens on the channel the account showed last, which may be a
/// server's: its home button, the first in the server list, shows the DM
/// list, headed by "Find or start a conversation". Until Phoenix has
/// connected there is neither, which is waited for.
pub(crate) fn show_the_dm_list(window: HWND) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        screen::click(window, 44, 60);
        thread::sleep(Duration::from_secs(2));
        let shown = screen::capture(window).and_then(|home| screen::read_text(&home));
        let connected = shown.is_ok_and(|lines| lines.iter().any(|line| line.text.contains("Find or start")));
        if connected || Instant::now() > deadline {
            return;
        }
    }
}

/// Whether `line` names @Protonn in the DM list: under the window's top
/// bar, where an open conversation has its name as a heading, and over the
/// account's own panel at the foot, whose name may read the same. A click
/// on either opens a profile.
fn in_the_dm_list(line: &screen::Line, view: &screen::Capture) -> bool {
    names_the_conversation(&line.text) && line.x < view.list_end() && line.y > 90 && line.bottom < view.height - 110
}

/// A test Phoenix's window with the @Protonn conversation open in it, found
/// by its name in the DM list, never by position; and what it shows.
pub(crate) fn open_conversation(phoenix: &Phoenix, captures: &Path, name: &str) -> Result<(HWND, screen::Capture)> {
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    // Phoenix replaces its startup window with the main one; let it settle.
    thread::sleep(Duration::from_secs(20));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    show_the_dm_list(window);
    let mut home_view = screen::capture(window)?;
    let mut lines = screen::read_text(&home_view)?;
    // Streamer Mode comes on by itself while OBS runs, and cuts names short.
    // It is this device's own setting, kept in the tests' own folder.
    if lines.iter().any(|line| line.text.starts_with("Streamer Mode is enabled"))
        && let Some(disable) = lines.iter().find(|line| line.text == "Disable" && line.y < 120)
    {
        println!("Streamer Mode is on; switching it off in the test Phoenix.");
        let (x, y) = disable.center();
        screen::click(window, x, y);
        thread::sleep(Duration::from_secs(3));
        home_view = screen::capture(window)?;
        lines = screen::read_text(&home_view)?;
    }
    home_view.save(&captures.join(format!("{name}-home.bmp")));
    let row = lines.iter().filter(|line| in_the_dm_list(line, &home_view)).min_by_key(|line| line.x).ok_or_else(|| {
        let list: Vec<&str> =
            lines.iter().filter(|line| line.x < home_view.list_end()).map(|line| line.text.as_str()).take(30).collect();
        format!("no \"{CONVERSATION}\" row in the DM list, which reads {list:?}")
    })?;
    let (x, y) = row.center();
    screen::click(window, x, y);
    thread::sleep(Duration::from_secs(4));
    let mut opened = screen::capture(window)?;
    // Phoenix's own notice over the message box when a page of the
    // conversation did not arrive: its button asks for it again.
    for attempt in 0..3 {
        let lines = screen::read_text(&opened)?;
        let Some(notice) = lines.iter().find(|line| line.text.contains("Failed to Load")) else { break };
        println!("Phoenix says \"{}\" (attempt {attempt}); asking again.", notice.text);
        opened.save(&captures.join(format!("{name}-failed-to-load-{attempt}.bmp")));
        // The button ends the notice: read as its own line, or as the
        // end of the notice's.
        let again = if notice.text.contains("Try Again") {
            (notice.right - 35, notice.center().1)
        } else {
            lines
                .iter()
                .find(|line| line.text.contains("Try Again") && (line.y - notice.y).abs() < 30)
                .map_or((notice.right + 80, notice.center().1), screen::Line::center)
        };
        screen::click(window, again.0, again.1);
        thread::sleep(Duration::from_secs(5));
        opened = screen::capture(window)?;
    }
    // A check stopped between typing a line and sending it leaves the line
    // in the message box, where the next check finds no placeholder. The
    // window's title says whose conversation it is: the line is deleted.
    let lines = screen::read_text(&opened)?;
    let title = screen::title(window);
    if !lines.iter().any(is_message_box) && title.starts_with(&format!("@{CONVERSATION} ")) {
        let draft = lines
            .iter()
            .filter(|line| line.y > opened.height - 160 && line.x > opened.width / 6 && line.x < opened.width / 2)
            .max_by_key(|line| line.y);
        if let Some(draft) = draft {
            println!("A line was left unsent in the message box of {title:?}; deleting it.");
            let (x, y) = draft.center();
            screen::click(window, x, y);
            thread::sleep(Duration::from_millis(500));
            // All of it selected and deleted at once: a Backspace more in
            // an empty box is a key Phoenix or a plugin may act on.
            screen::press_with_key_state(window, &[0x11], 0x41, 0x1E)?;
            screen::press_backspace(window, 1);
            // The placeholder is back once the last of it is gone.
            for _ in 0..10 {
                thread::sleep(Duration::from_secs(1));
                opened = screen::capture(window)?;
                if screen::read_text(&opened)?.iter().any(is_message_box) {
                    break;
                }
            }
        }
    }
    opened.save(&captures.join(format!("{name}-conversation.bmp")));
    Ok((window, opened))
}

/// `live-open [plugin ...]`: opens the @Protonn conversation in a test
/// Phoenix with only those bundled plugins on, and says whether Phoenix
/// loaded its messages. Nothing is typed or sent.
pub fn open(plugins: &[&str]) -> Result {
    files::build()?;
    let home = files::test_home("live-open")?;
    for plugin in plugins {
        let source = files::root().join("native").join("plugins").join(plugin);
        let installed = crate::install::install_plugin(&source, &home.join("plugins"))?;
        protoncord_sandbox::grants::approve_manifest(&home.join("data"), &installed)?;
        crate::phoenix::set_enabled(&installed, true)?;
    }
    let phoenix = Phoenix::launch(&home, &[])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let (_, opened) = open_conversation(&phoenix, &captures, "open")?;
    let lines = screen::read_text(&opened)?;
    let failed = lines.iter().any(|line| line.text.contains("Failed to Load"));
    println!("The conversation is open with {:?}; its messages {}.", plugins, if failed { "did not load" } else { "are loaded" });
    for entry in phoenix.log().lines().filter(|entry| entry.contains("selected startup UI features")) {
        println!("  {entry}");
    }
    Ok(())
}

/// `live-drop [plugin ...]`: drags a file onto the @Protonn conversation
/// in a test Phoenix with only those bundled plugins on, the way Explorer
/// does (through the window's own drop target, see
/// native/host/src/test_input.rs), and says whether Phoenix took the drop
/// and showed the file in the message box. Nothing is sent: the test
/// Phoenix keeps its data, and so the draft, in a folder of this check's
/// own.
pub fn drop_file(plugins: &[&str]) -> Result {
    files::build()?;
    let home = files::test_home("live-drop")?;
    for plugin in plugins {
        let source = files::root().join("native").join("plugins").join(plugin);
        let installed = crate::install::install_plugin(&source, &home.join("plugins"))?;
        protoncord_sandbox::grants::approve_manifest(&home.join("data"), &installed)?;
        crate::phoenix::set_enabled(&installed, true)?;
    }
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let name = format!("drop-{stamp}.txt");
    let file = captures.join(&name);
    fs::write(&file, format!("ProtonnCord drop check {stamp}\n")).map_err(|error| error.to_string())?;
    // A data folder of the check's own, signed in as the shared one is, so
    // the dropped file's draft is never in another check's message box.
    let shared = crate::phoenix::test_data()?;
    let data = home.join("phoenix-data");
    fs::create_dir_all(&data).map_err(|error| error.to_string())?;
    for kept in ["accounts.json", "session.json", crate::phoenix::SECRETS] {
        if let Ok(bytes) = fs::read(shared.join(kept)) {
            fs::write(data.join(kept), bytes).map_err(|error| error.to_string())?;
        }
    }
    crate::phoenix::fresh_start(&data);
    let (dropped_path, data_path) = (file.to_string_lossy().into_owned(), data.to_string_lossy().into_owned());
    let phoenix = Phoenix::launch(&home, &[("PROTONCORD_TEST_DROP", &dropped_path), (crate::phoenix::DATA_DIR, &data_path)])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    let (window, opened) = open_conversation(&phoenix, &captures, "drop")?;
    phoenix.wait_for_log("a test can drop a file on the window", 1, Duration::from_secs(30))?;
    // With PROTONCORD_DROP_AFTER_SETTINGS, ProtonnCord's Plugins page is
    // opened and closed first, as the user did before drags failed.
    if std::env::var_os("PROTONCORD_DROP_AFTER_SETTINGS").is_some() {
        let ui = crate::e2e::Ui { window, captures: captures.clone(), phoenix: &phoenix };
        ui.open_settings()?;
        ui.group_in_view("drop-settings")?;
        ui.open("Plugins")?;
        thread::sleep(Duration::from_secs(3));
        screen::capture(window)?.save(&captures.join("drop-plugins.bmp"));
        screen::press_escape(window);
        thread::sleep(Duration::from_secs(3));
        composer_row(&screen::capture(window)?)?;
        println!("ProtonnCord's Plugins page was opened and closed.");
    }
    // The keyboard is taken from the message box first, as a click on the
    // conversation does, to see the drop give it back.
    // The + left of the message box takes it, and Escape shuts its menu.
    let (field, _) = composer_row(&screen::capture(window)?)?;
    screen::click(window, field.x - 36, field.center().1);
    thread::sleep(Duration::from_secs(1));
    screen::press_escape(window);
    thread::sleep(Duration::from_secs(1));
    if std::env::var_os("PROTONCORD_DROP_PROBE_BLUR").is_some() {
        for unit in "zqx".encode_utf16() {
            use windows::Win32::{
                Foundation::{LPARAM, WPARAM},
                UI::WindowsAndMessaging::{PostMessageW, WM_CHAR},
            };
            // SAFETY: a character posted to a live window.
            let _ = unsafe { PostMessageW(Some(window), WM_CHAR, WPARAM(usize::from(unit)), LPARAM(1)) };
        }
        thread::sleep(Duration::from_secs(2));
        let probe = screen::capture(window)?;
        probe.save(&captures.join("drop-blur-probe.bmp"));
        let in_box = screen::read_text(&probe)?.iter().any(|line| line.y > probe.height * 2 / 3 && line.text.contains("zqx"));
        println!("Before the drop, typing {} the message box.", if in_box { "went into" } else { "did not reach" });
    }
    let desktop_log = data.join("logs").join("discord-desktop.log");
    let from = fs::metadata(&desktop_log).map_or(0, |file| file.len());
    // Over the middle of the conversation, or with PROTONCORD_DROP_AT
    // `box` on the message box or `lock` on the composer's last button,
    // moving a little, as a hand does.
    let at = std::env::var("PROTONCORD_DROP_AT").unwrap_or_default();
    let (x, y) = match at.as_str() {
        "box" => composer_row(&opened)?.0.center(),
        "lock" => *composer_row(&opened)?.1.last().ok_or("the composer shows no buttons")?,
        _ => (opened.width * 3 / 5, opened.height / 2),
    };
    let x = if at.is_empty() { x } else { x - 24 };
    println!("Dropping at {x}, {y} ({}).", if at.is_empty() { "middle" } else { &at });
    // PROTONCORD_DROP_MODE: `real` (Windows' own drag, from this process),
    // `com` (the drop target's calls from this process through COM) or
    // `in-process` (the host calls the drop target on Phoenix's thread).
    let mode = std::env::var("PROTONCORD_DROP_MODE").unwrap_or_else(|_| "real".into());
    println!("Dragging the {mode} way.");
    if mode == "real" {
        // The host reports the stacks the drop target is called from.
        drag_step(window, 5, x, y);
        // A file is dragged from another window, which has the keyboard:
        // Phoenix is told it lost it, as when the user clicked Explorer.
        if std::env::var_os("PROTONCORD_DROP_UNFOCUSED").is_some() {
            use windows::Win32::{
                Foundation::{LPARAM, WPARAM},
                UI::WindowsAndMessaging::{PostMessageW, WM_ACTIVATE, WM_ACTIVATEAPP, WM_KILLFOCUS},
            };
            // SAFETY: messages posted to a live window.
            unsafe {
                let _ = PostMessageW(Some(window), WM_ACTIVATEAPP, WPARAM(0), LPARAM(0));
                let _ = PostMessageW(Some(window), WM_ACTIVATE, WPARAM(0), LPARAM(0));
                let _ = PostMessageW(Some(window), WM_KILLFOCUS, WPARAM(0), LPARAM(0));
            }
            println!("Phoenix was told another window has the keyboard.");
        }
        // The mouse came from another window: Phoenix saw it leave its own.
        if std::env::var_os("PROTONCORD_DROP_MOUSE_LEFT").is_some() {
            use windows::Win32::{
                Foundation::{LPARAM, WPARAM},
                UI::WindowsAndMessaging::PostMessageW,
            };
            const WM_MOUSELEAVE: u32 = 0x02a3;
            // SAFETY: a message posted to a live window.
            let _ = unsafe { PostMessageW(Some(window), WM_MOUSELEAVE, WPARAM(0), LPARAM(0)) };
            println!("Phoenix was told the mouse left its window.");
        }
        thread::sleep(Duration::from_secs(1));
        let points: Vec<(i32, i32)> = (0..=6).map(|step| screen_point(window, x + step * 4, y)).collect();
        let file = file.clone();
        thread::spawn(move || crate::drag::drag(&file, &points)).join().map_err(|_| "the drag panicked".to_owned())??;
    } else if mode == "in-process" {
        drag_step(window, 1, x, y);
        for step in 0..6 {
            thread::sleep(Duration::from_millis(250));
            drag_step(window, 2, x + step * 4, y);
        }
        thread::sleep(Duration::from_secs(1));
        screen::capture(window)?.save(&captures.join("drop-over.bmp"));
        drag_step(window, 3, x + 20, y);
    } else {
        // From this process, through COM, as Explorer drags.
        let marshalled = PathBuf::from(format!("{dropped_path}.marshal"));
        drag_step(window, 5, x, y);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !marshalled.is_file() {
            if Instant::now() > deadline {
                return Err("the host did not marshal Phoenix's drop target".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
        let bytes = fs::read(&marshalled).map_err(|error| error.to_string())?;
        let points: Vec<(i32, i32)> = (0..=6).map(|step| screen_point(window, x + step * 4, y)).collect();
        let (file, captures) = (file.clone(), captures.clone());
        let screen_window = window.0 as usize;
        thread::spawn(move || drag_from_here(&bytes, &file, &points, screen_window, &captures))
            .join()
            .map_err(|_| "the drag panicked".to_owned())??;
    }
    thread::sleep(Duration::from_secs(4));
    let dropped = screen::capture(window)?;
    dropped.save(&captures.join("drop-dropped.bmp"));
    let shown = screen::read_text(&dropped)?.iter().any(|line| crate::catalogue::shows_file(&line.text, &name));
    // Typed with no click after the drop: the message box should have it.
    let typed = format!("dropped{}", stamp % 1000);
    for unit in typed.encode_utf16() {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{PostMessageW, WM_CHAR},
        };
        // SAFETY: a character posted to a live window.
        let _ = unsafe { PostMessageW(Some(window), WM_CHAR, WPARAM(usize::from(unit)), LPARAM(1)) };
    }
    thread::sleep(Duration::from_secs(2));
    let after = screen::capture(window)?;
    after.save(&captures.join("drop-typed.bmp"));
    let in_box = screen::read_text(&after)?
        .iter()
        .any(|line| line.y > after.height * 2 / 3 && line.text.split_whitespace().collect::<String>().contains(&typed));
    println!("Typing after the drop {} the message box.", if in_box { "went into" } else { "did not reach" });
    for entry in phoenix.log().lines().filter(|entry| entry.contains("[test-input] drag")) {
        println!("  host: {entry}");
    }
    let log = fs::read(&desktop_log).unwrap_or_default();
    let since = String::from_utf8_lossy(log.get(from as usize..).unwrap_or_default()).into_owned();
    let drags: Vec<&str> = since.lines().filter(|line| line.contains("drag_log") || line.contains("uploads")).collect();
    for line in &drags {
        let message = line.split("\"message\":\"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or(line);
        let fields = line.split("\"fields\":").nth(1).and_then(|rest| rest.split('}').next()).unwrap_or("");
        println!("  phoenix: {message} {fields}}}");
    }
    let took = drags.iter().any(|line| line.contains("external drop on the chat"));
    println!(
        "With {plugins:?}: Phoenix {} the drop, and the message box {} {name}. See {}.",
        if took { "took" } else { "never saw" },
        if shown { "shows" } else { "does not show" },
        captures.join("drop-dropped.bmp").display()
    );
    if !(took && shown) {
        return Err("the dropped file was not attached".into());
    }
    if !in_box {
        return Err(format!("the message box did not have the keyboard after the drop; see {}", captures.join("drop-typed.bmp").display()));
    }
    Ok(())
}

/// The screen point of the window point `x`, `y`.
fn screen_point(window: HWND, x: i32, y: i32) -> (i32, i32) {
    use windows::Win32::{Foundation::RECT, UI::WindowsAndMessaging::GetWindowRect};
    let mut rect = RECT::default();
    // SAFETY: a read-only query of a live window.
    let _ = unsafe { GetWindowRect(window, &mut rect) };
    (rect.left + x, rect.top + y)
}

/// Drags `file` over Phoenix's drop target, marshalled in `bytes`, from
/// this process as Explorer does, through the screen `points`: enter,
/// a few moves, then the drop, each
/// a COM call into Phoenix's UI thread. The shell's data object for the
/// file stays here, where Phoenix calls back for the file's name.
fn drag_from_here(bytes: &[u8], file: &Path, points: &[(i32, i32)], window: usize, captures: &Path) -> Result {
    use windows::{
        Win32::{
            Foundation::POINTL,
            System::{
                Com::{
                    COINIT_MULTITHREADED, CoInitializeEx, IDataObject, Marshal::CoUnmarshalInterface,
                    StructuredStorage::CreateStreamOnHGlobal,
                },
                Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropTarget},
                SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
            },
            UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName},
        },
        core::HSTRING,
    };
    let offered = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    // SAFETY: COM on this thread of the check's own; every object is
    // released when dropped.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let stream = CreateStreamOnHGlobal(Default::default(), true).map_err(|error| error.to_string())?;
        stream.Write(bytes.as_ptr().cast(), bytes.len() as u32, None).ok().map_err(|error| error.to_string())?;
        stream.Seek(0, windows::Win32::System::Com::STREAM_SEEK_SET, None).map_err(|error| error.to_string())?;
        let target: IDropTarget = CoUnmarshalInterface(&stream).map_err(|error| format!("cannot unmarshal the drop target: {error}"))?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file.as_os_str()), None).map_err(|error| error.to_string())?;
        let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).map_err(|error| error.to_string())?;
        let at = |step: usize| {
            let (x, y) = points[step.min(points.len() - 1)];
            POINTL { x, y }
        };
        let mut effect: DROPEFFECT = offered;
        target.DragEnter(&data, MODIFIERKEYS_FLAGS(MK_LBUTTON.0), at(0), &mut effect).map_err(|error| format!("DragEnter: {error}"))?;
        println!("  here: drag enter, effect {}", effect.0);
        for step in 1..=6 {
            thread::sleep(Duration::from_millis(250));
            effect = offered;
            target.DragOver(MODIFIERKEYS_FLAGS(MK_LBUTTON.0), at(step), &mut effect).map_err(|error| format!("DragOver: {error}"))?;
        }
        println!("  here: drag over, effect {}", effect.0);
        thread::sleep(Duration::from_secs(1));
        let _ = screen::capture(HWND(window as *mut _)).map(|capture| capture.save(&captures.join("drop-over.bmp")));
        effect = offered;
        target.Drop(&data, MODIFIERKEYS_FLAGS(0), at(6), &mut effect).map_err(|error| format!("Drop: {error}"))?;
        println!("  here: dropped, effect {}", effect.0);
    }
    Ok(())
}

/// Has the test Phoenix's host do step `step` (1 enter, 2 over, 3 drop,
/// 4 leave) of a file drag at the window point `x`, `y`.
fn drag_step(window: HWND, step: usize, x: i32, y: i32) {
    use windows::{
        Win32::{
            Foundation::{LPARAM, POINT, RECT, WPARAM},
            Graphics::Gdi::ClientToScreen,
            UI::WindowsAndMessaging::{GetWindowRect, PostMessageW, RegisterWindowMessageW},
        },
        core::w,
    };
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and a registered message posted to a live
    // window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
        let message = RegisterWindowMessageW(w!("ProtonCordTestDrop"));
        let _ = PostMessageW(Some(window), message, WPARAM(step), LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff)));
    }
}

/// `live-mcp`: starts a test Phoenix with DiscordMCP on, then starts the
/// tool server as it was installed beside the plugin and uses it as an AI
/// tool would (see [`crate::mcp`]): it lists, reads and searches, then
/// sends, edits, reacts to and deletes a message of its own, with a file,
/// in the test conversation it finds by name, and waits for its own
/// message as an event. It prints counts, never names, IDs or what anyone
/// wrote.
pub fn mcp() -> Result {
    files::build()?;
    let home = files::test_home("live-mcp")?;
    let source = files::root().join("native").join("plugins").join("discord-mcp");
    let installed = install::install_plugin(&source, &home.join("plugins"))?;
    protoncord_sandbox::grants::approve_manifest(&home.join("data"), &installed)?;
    set_enabled(&installed, true)?;
    let phoenix = Phoenix::launch(&home, &[])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    // The plugin makes the folder the two talk through when it starts.
    let folder = home.join("data").join("protonncord.discord-mcp");
    let deadline = Instant::now() + Duration::from_secs(90);
    while !folder.join("config.json").exists() {
        if Instant::now() > deadline {
            return Err(format!("DiscordMCP did not make its folder ready: {}", folder.display()));
        }
        thread::sleep(Duration::from_millis(250));
    }
    // The program as installed, with nothing telling it where that folder
    // is: it finds it from where it is, as it does for a user.
    let checked = crate::mcp::check(&installed.join("protonncord-discord-mcp.exe"), CONVERSATION, &home.join("mcp-scratch"));
    for entry in phoenix.log().lines().filter(|entry| entry.contains("WARN") && (entry.contains("discord-mcp") || entry.contains("[actions]"))) {
        println!("  {entry}");
    }
    checked
}

/// Sends `count` lines to the test conversation with no plugin on, and
/// fails if Discord answered any of Phoenix's requests 401 meanwhile, by
/// Phoenix's own log. A request built without the account's authorization
/// is answered so: the host's gate on the request builder once left the
/// builder's fifth argument to chance (see `protoncord_hook::arguments`).
pub fn soak(count: usize) -> Result {
    files::build()?;
    let home = files::test_home("live-soak")?;
    let log = crate::phoenix::test_data()?.join("logs").join("libdiscord.log");
    let before = fs::metadata(&log).map_or(0, |file| file.len());
    let phoenix = Phoenix::launch(&home, &[])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let (window, _) = open_conversation(&phoenix, &captures, "soak")?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    crate::catalogue::send_in_the_open_dm(window, &captures, "soak-first", &format!("soak 1 of {count}"))?;
    for index in 2..=count {
        screen::type_text(window, &format!("soak {index} of {count} {stamp}"));
        thread::sleep(Duration::from_millis(700));
        screen::press_enter(window);
        // Discord takes five messages in five seconds from one account.
        thread::sleep(Duration::from_millis(1800));
    }
    thread::sleep(Duration::from_secs(4));
    let shown = screen::capture(window)?;
    shown.save(&captures.join("soak-sent.bmp"));
    let lines = screen::read_text(&shown)?;
    let last = format!("soak {count} of {count}");
    if count > 1 && !lines.iter().any(|line| line.text.contains(&last)) {
        return Err(format!("\"{last}\" is not shown; see soak-sent.bmp"));
    }
    let written = fs::read(&log).map_err(|error| format!("cannot read {}: {error}", log.display()))?;
    // The log starts again when it is full.
    let new = String::from_utf8_lossy(written.get(before as usize..).unwrap_or(&written)).into_owned();
    let refused = new.lines().filter(|line| line.contains("401: Unauthorized")).count();
    println!("Sent {count} lines; Discord answered {refused} of Phoenix's requests 401.");
    if refused > 0 {
        return Err(format!("Discord answered {refused} requests 401; see {}", log.display()));
    }
    Ok(())
}

/// The server a check that needs server roles reads: `PROTONCORD_LIVE_SERVER`,
/// else the file `.protonncord\live-server` in the user's profile, else the
/// first server in the server list that opens a text channel. Only its name
/// is used, to find it in the server list by its tooltip.
pub(crate) fn server_wanted() -> Option<String> {
    let kept = std::env::var_os("USERPROFILE").map(|profile| PathBuf::from(profile).join(".protonncord").join("live-server"));
    std::env::var("PROTONCORD_LIVE_SERVER")
        .ok()
        .or_else(|| kept.and_then(|path| fs::read_to_string(path).ok()))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// A test Phoenix's window with a text channel of a server open in it, for
/// reading only: nothing is typed, sent or clicked in the channel.
///
/// The server list is hovered from the top, one icon at a time, and each
/// tooltip read. The server is the one named by [`server_wanted`], or the
/// first that is not a folder. Clicking a server opens the text channel last
/// read in it (never a voice channel); the window's title, `#channel |
/// Server - Discord`, must then name a text channel of that server, or
/// nothing more is done. A folder is told by its tooltip, which lists its
/// servers; one with a name of its own reads like a server, and is clicked
/// again to leave it as it was. Returns the window and the title.
pub(crate) fn open_server_channel(phoenix: &Phoenix, captures: &Path, name: &str) -> Result<(HWND, String)> {
    let mut opened = None;
    visit_server_channels(phoenix, captures, name, 1, |window, title| {
        opened = Some((window, title.to_owned()));
        Ok(true)
    })?;
    opened.ok_or_else(|| "no server channel was opened".into())
}

/// Opens a text channel of a server, as [`open_server_channel`] does, and
/// gives it to `visit`, which reads it and says whether it had what it
/// looked for. Without a server named by [`server_wanted`], when it did
/// not, the next server down the list is opened and given to `visit`, up
/// to `most` servers; a server that opens something other than a text
/// channel is then passed over. Returns whether a visit found what it
/// looked for.
pub(crate) fn visit_server_channels(
    phoenix: &Phoenix,
    captures: &Path,
    name: &str,
    most: usize,
    mut visit: impl FnMut(HWND, &str) -> Result<bool>,
) -> Result<bool> {
    screen::send_to_back(screen::wait_for_window(phoenix.pid, Duration::from_secs(45))?);
    thread::sleep(Duration::from_secs(20));
    let window = screen::wait_for_window(phoenix.pid, Duration::from_secs(30))?;
    screen::send_to_back(window);
    // Phoenix opens where it was left, which may be a server.
    show_the_dm_list(window);
    let home = screen::capture(window)?;
    home.save(&captures.join(format!("{name}-home.bmp")));
    let mut before = screen::read_text(&home)?;
    let mut height = home.height;
    let wanted = server_wanted();
    // The server list is the column left of the DM list, whose search box
    // ("Find or start a conversation") starts a little right of it.
    let search = before
        .iter()
        .find(|line| line.text.contains("Find or start"))
        .ok_or("the DM list is not showing; the server list cannot be found")?;
    let rail = (search.x - 60).max(20) / 2;
    let mut seen = Vec::new();
    let mut visited = 0;
    // Servers start below the short line under Direct Messages and its
    // unread DMs, which are never hovered: clicking one would open a DM.
    let separator = servers_start(&home, rail, search.y - 60, search.y + 400)
        .ok_or("the line above the servers in the server list was not found")?;
    let mut y = separator + 28;
    while y < height - 120 && visited < most {
        screen::hover(window, rail, y);
        thread::sleep(Duration::from_millis(600));
        let hovered = screen::capture(window)?;
        let lines = screen::read_text(&hovered)?;
        let tip: Vec<&screen::Line> = lines
            .iter()
            .filter(|line| line.x > rail + 20 && line.x < hovered.width / 2 && (line.center().1 - y).abs() < 24)
            .filter(|line| !before.iter().any(|old| old.text == line.text && (old.y - line.y).abs() < 4))
            .collect();
        let tip = tip.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join(" ");
        if !tip.is_empty() && seen.last().is_none_or(|(_, last): &(i32, String)| *last != tip) {
            // A folder's tooltip lists its servers, separated by commas.
            let folder = tip.contains(", ");
            let chosen = !folder && wanted.as_ref().is_none_or(|wanted| tip.to_lowercase().contains(&wanted.to_lowercase()));
            seen.push((y, tip.clone()));
            if chosen {
                let from = screen::title(window);
                screen::click(window, rail, y);
                // The title follows the channel a moment after it opens.
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut title = String::new();
                while Instant::now() < deadline {
                    thread::sleep(Duration::from_secs(1));
                    title = screen::title(window);
                    if title.starts_with('#') {
                        break;
                    }
                }
                if title == from {
                    println!("{name}: \"{tip}\" is a folder; passed over");
                    screen::click(window, rail, y);
                    thread::sleep(Duration::from_secs(1));
                    y += 24;
                    continue;
                }
                visited += 1;
                thread::sleep(Duration::from_secs(2));
                let opened = screen::capture(window)?;
                let shot = if visited == 1 { format!("{name}-server.bmp") } else { format!("{name}-server-{visited}.bmp") };
                opened.save(&captures.join(shot));
                let text_channel = title.starts_with('#') && title.contains(" | ");
                let more = wanted.is_none() && visited < most;
                if !text_channel && !more {
                    return Err(format!("the server \"{tip}\" opened \"{title}\", not a text channel; nothing more was done"));
                }
                if text_channel {
                    println!("{name}: opened {title}");
                    if visit(window, &title)? {
                        return Ok(true);
                    }
                    if wanted.is_some() {
                        return Ok(false);
                    }
                } else {
                    println!("{name}: the server \"{tip}\" opened \"{title}\", not a text channel; passed over");
                }
                // What the window shows now, so the next tooltip is told
                // apart from it.
                let shown = screen::capture(window)?;
                height = shown.height;
                before = screen::read_text(&shown)?;
            }
        }
        y += 24;
    }
    if visited > 0 {
        return Ok(false);
    }
    Err(format!("no server {} in the server list, whose tooltips read {seen:?}", wanted.as_deref().unwrap_or("that is not a folder")))
}

/// The row of the short line between Direct Messages (and its unread DMs)
/// and the servers in the server list centred on `rail`, looked for from
/// `top` to `bottom`: one to three rows that are each one even colour
/// across the middle of the column, unlike the even background just above
/// and below.
pub(crate) fn rail_separator(capture: &screen::Capture, rail: i32, top: i32, bottom: i32) -> Option<i32> {
    let row = |y: i32| -> Option<[i32; 3]> {
        if y < 0 || y >= capture.height {
            return None;
        }
        // The line is 32 pixels long, and `rail` may be a few off its
        // middle, as the DM list's search text it is told by starts
        // further right in a wider list.
        let pixels: Vec<[u8; 3]> = (rail - 8..=rail + 8).map(|x| capture.pixel(x, y)).collect();
        let first = pixels[0];
        let even = pixels.iter().all(|pixel| pixel.iter().zip(first).all(|(&a, b)| (i32::from(a) - i32::from(b)).abs() <= 6));
        even.then(|| first.map(i32::from))
    };
    let differs = |a: [i32; 3], b: [i32; 3]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum::<i32>() > 18;
    (top.max(4)..bottom.min(capture.height - 8)).find(|&y| {
        let (Some(above), Some(line)) = (row(y - 3), row(y)) else { return false };
        // The line is at most three rows thick, with background under it.
        let below = (1..=3).find_map(|thick| row(y + thick).filter(|&under| !differs(under, above) && differs(line, under)));
        differs(line, above) && below.is_some() && row(y - 1).is_some_and(|before| !differs(before, above))
    })
}

/// Where the servers start in the server list, as [`rail_separator`]
/// gives it: its line, or, from 2.0.101652, which draws no line there, a
/// little above the first icon under the home button. The home button is
/// the first thing in the rail from `top` that is not its background.
pub(crate) fn servers_start(capture: &screen::Capture, rail: i32, top: i32, bottom: i32) -> Option<i32> {
    if let Some(separator) = rail_separator(capture, rail, top, bottom) {
        return Some(separator);
    }
    let top = top.max(4);
    let bottom = bottom.min(capture.height - 8);
    // The rail's background: the colour most of the band above the home
    // button has (`top` is 60 rows above the DM list's search box, which
    // the home button is level with; the window's frame may be in it too).
    let mut counts = std::collections::HashMap::new();
    for y in top..(top + 36).min(bottom) {
        *counts.entry(capture.pixel(rail, y)).or_insert(0) += 1;
    }
    let background = counts.into_iter().max_by_key(|&(_, count)| count)?.0.map(i32::from);
    let drawn = |y: i32| capture.pixel(rail, y).iter().zip(background).map(|(&a, b)| (i32::from(a) - b).abs()).sum::<i32>() > 18;
    // From the search box's level, inside the home button.
    let mut y = top + 60;
    // The first gap of six rows or more: the home button and its badge
    // may leave a few rows of background between them.
    loop {
        let gap = (y..bottom).find(|&y| !drawn(y))?;
        let next = (gap..bottom).find(|&y| drawn(y))?;
        if next - gap >= 6 {
            return Some(next - 8);
        }
        y = next;
    }
}

fn shows(lines: &[screen::Line], text: &str) -> bool {
    lines.iter().any(|line| line.text.contains(text))
}

/// The dialog a composer button opens in a test Phoenix's window, by the
/// title in its heading.
struct Dialog<'a> {
    window: HWND,
    captures: &'a Path,
    title: &'a str,
}

impl Dialog<'_> {
    fn saved(&self, capture: &screen::Capture, name: &str) -> String {
        let path = self.captures.join(name);
        capture.save(&path);
        path.display().to_string()
    }

    /// The dialog's heading: a line that is its title and no more.
    fn heading(&self, lines: &[screen::Line]) -> Option<screen::Line> {
        lines.iter().find(|line| line.text.trim() == self.title).cloned()
    }

    /// Whether the dialog shows `text`, as whole words of a line level with
    /// its heading or under it. The conversation under the shade has words
    /// of its own, such as its name over the dialog and "Shared a key".
    fn shows(&self, lines: &[screen::Line], text: &str) -> bool {
        let Ok((heading, close)) = self.top(lines) else { return false };
        let wanted: Vec<_> = text.split_whitespace().collect();
        lines
            .iter()
            .filter(|line| line.bottom > heading.y && line.x >= heading.x - 24 && line.x <= close.right + 24)
            .any(|line| line.text.split_whitespace().collect::<Vec<_>>().windows(wanted.len()).any(|words| words == wanted))
    }

    /// Clicks `(x, y)`, the composer button or a control of the dialog, and
    /// waits for the dialog to show all of `wanted`.
    fn open(&self, (x, y): (i32, i32), name: &str, wanted: &[&str]) -> Result<(screen::Capture, Vec<screen::Line>)> {
        screen::click(self.window, x, y);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            thread::sleep(Duration::from_secs(1));
            let shown = screen::capture(self.window)?;
            let path = self.saved(&shown, name);
            let mut lines = screen::read_text(&shown)?;
            if let Ok((heading, close)) = self.top(&lines) {
                // Enlarged too: the name under the heading is small.
                let area = (heading.x - 24, heading.y - 8, close.right + 24, shown.height);
                lines.extend(screen::read_text_in(&shown, area, 2)?);
            }
            let missing: Vec<_> = wanted.iter().filter(|wanted| !self.shows(&lines, wanted)).collect();
            if missing.is_empty() {
                return Ok((shown, lines));
            }
            if Instant::now() > deadline {
                return Err(format!("the menu did not show {missing:?}; see {path}"));
            }
        }
    }

    /// The dialog's heading and its Close: the one beside the heading.
    fn top(&self, lines: &[screen::Line]) -> Result<(screen::Line, screen::Line)> {
        let heading = self.heading(lines).ok_or("no heading in the menu")?;
        let close = lines
            .iter()
            .filter(|line| line.text == "Close")
            .min_by_key(|line| (line.center().1 - heading.center().1).abs())
            .ok_or("no Close in the menu")?;
        Ok((heading, close.clone()))
    }

    /// Clicks `close` and waits for the conversation to be as it was.
    fn close(&self, close: &screen::Line, name: &str) -> Result {
        self.closed_by(close.center(), "Close", name)
    }

    /// Clicks `(x, y)`, which is `what`, and waits for the conversation
    /// to be as it was: the dialog gone and the message box back.
    fn closed_by(&self, (x, y): (i32, i32), what: &str, name: &str) -> Result {
        screen::click(self.window, x, y);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            thread::sleep(Duration::from_secs(1));
            let closed = screen::capture(self.window)?;
            let path = self.saved(&closed, name);
            let lines = screen::read_text(&closed)?;
            if self.heading(&lines).is_none() && lines.iter().any(is_message_box) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("{what} did not close the menu; see {path}"));
            }
        }
    }
}

/// `live-menu`: opens Secure Messaging's menu from the lock in the
/// @Protonn test DM and checks that it is a dialog in the middle of the
/// whole window that keeps the mouse from what is under it and closes when
/// clicked beside; then, with a test plugin's longer menu in a small
/// window, that the dialog keeps to the window and scrolls. Nothing is
/// typed and nothing is sent: only composer buttons, Close and, under the
/// dialog's shade, Friends are clicked.
pub fn menu() -> Result {
    files::build()?;
    over_the_window()?;
    scrolling()
}

/// Secure Messaging's menu, as a dialog over the window.
fn over_the_window() -> Result {
    let home = files::test_home("live-menu")?;
    let plugin = install::install_plugin(
        &files::root().join("native").join("plugins").join("secure-messaging"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    let phoenix = Phoenix::launch(&home, &[])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    let captures = home.join("captures");
    std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let (window, opened) = open_conversation(&phoenix, &captures, "menu")?;
    let (field, lock_x) = lock(&opened)?;
    let dialog = Dialog { window, captures: &captures, title: "Secure Messaging" };
    // What Windows is told is in the title bar: its buttons, from the right,
    // and the part a window is moved by, at its top, middle and foot.
    let title_bar = |width: i32| {
        [(width - 25, 24), (width - 61, 24), (width - 97, 24), (width / 4, 6), (width / 4, 24), (width / 4, 36)]
            .map(|(x, y)| screen::hit_test(window, x, y))
    };
    let title_before = title_bar(opened.width);
    println!("The title bar answers {title_before:?}.");

    let all = ["Encrypt", CONVERSATION, "Your key", "Share", "Close"];
    let (shown, lines) = dialog.open((lock_x, field.center().1), "menu.bmp", &all)?;
    let path = captures.join("menu.bmp").display().to_string();
    // It is a dialog in the middle of the window, not a list at the lock
    // or a dialog over the conversation alone.
    let (heading, close) = dialog.top(&lines)?;
    let middle = (heading.x + close.right) / 2;
    let conversation = (field.x + lock_x) / 2;
    if (middle - shown.width / 2).abs() > shown.width / 24 || heading.y > shown.height / 2 {
        return Err(format!(
            "the menu is not in the middle of the window (its middle is {middle}, the window's {}); see {path}",
            shown.width / 2
        ));
    }
    // Its rows but the first may have come after it opened, under that one.
    let foot = lines
        .iter()
        .filter(|line| line.y > heading.y && line.text.split_whitespace().any(|word| word == "Share"))
        .map(|line| line.bottom)
        .min()
        .ok_or("no Share in the menu")?;
    let level = (heading.y + foot) / 2;
    if (level - shown.height / 2).abs() > shown.height / 12 {
        return Err(format!(
            "the menu is not half way down the window (its middle is at {level} of {}); see {path}",
            shown.height
        ));
    }
    println!("The lock opens the menu in the middle of the window.");

    // The whole window is dimmed behind it, not the conversation alone.
    let side = (field.x / 3, shown.height / 8, field.x * 2 / 3, shown.height / 2);
    let bar = (shown.width / 3, 8, shown.width * 2 / 3, 40);
    for (name, area) in [("DM list", side), ("title bar", bar)] {
        let (lit, dim) = (brightness(&opened, area), brightness(&shown, area));
        if dim > lit * 0.7 {
            return Err(format!(
                "the {name} is not dimmed behind the menu ({lit:.1} before, {dim:.1} with it open); see {path}"
            ));
        }
        println!("The {name} is dimmed: {lit:.1} to {dim:.1}.");
    }

    // The wheel does not reach what is under the shade: the conversation
    // stays where it was, and the menu open. What changes with nothing done,
    // such as an animated picture in the conversation, is not the wheel's
    // doing, so the squares it is in are left out.
    let above = (field.x, shown.height / 8, close.right, heading.y - 60);
    thread::sleep(Duration::from_secs(2));
    let still = screen::capture(window)?;
    dialog.saved(&still, "menu-still.bmp");
    let lively = lively(&shown, &still, above);
    screen::scroll(window, conversation, (above.1 + above.3) / 2, 6);
    thread::sleep(Duration::from_secs(2));
    let held = screen::capture(window)?;
    let path = dialog.saved(&held, "menu-held.bmp");
    let held_lines = screen::read_text(&held)?;
    if !dialog.shows(&held_lines, "Your key") || !dialog.shows(&held_lines, "Share") {
        return Err(format!("the wheel under the menu's shade closed it; see {path}"));
    }
    let (moved, left_out) = changed_except(&still, &held, above, &lively);
    if left_out > 0.8 {
        return Err(format!(
            "{:.0}% of the conversation changed with nothing done, too much to tell whether the wheel moved it; see {path}",
            left_out * 100.0
        ));
    }
    if moved > 0.02 {
        return Err(format!(
            "the conversation moved under the menu's shade ({:.1}% of it changed); see {path}",
            moved * 100.0
        ));
    }
    println!(
        "The wheel under the shade changes nothing ({:.2}% of the conversation differs, {:.0}% left out as changing by itself).",
        moved * 100.0,
        left_out * 100.0
    );

    // The title bar still works: Windows is told the same as before.
    let title_open = title_bar(shown.width);
    if title_open != title_before {
        return Err(format!(
            "the title bar answers {title_open:?} under the menu, {title_before:?} without it"
        ));
    }
    println!("The title bar answers the same under it.");

    // A click beside the dialog closes it, and reaches nothing under the
    // shade: on Friends, it leaves the conversation open.
    let friends = screen::read_text(&opened)?
        .into_iter()
        .find(|line| line.text == "Friends" && line.x < field.x)
        .ok_or("no Friends row beside the conversation")?;
    dialog.closed_by(friends.center(), "A click beside it", "menu-beside.bmp")?;
    println!("A click beside it closes it, and Friends under the shade is not opened.");

    let (_, lines) = dialog.open((lock_x, field.center().1), "menu-again.bmp", &["Your key", "Close"])?;
    let (_, close) = dialog.top(&lines)?;
    dialog.close(&close, "menu-closed.bmp")?;
    println!("Close closes it.");
    turned_on_and_off(&dialog, (lock_x, field.center().1))?;

    no_lock_in_a_server(&phoenix, &captures, &opened, (lock_x, field.center().1))?;
    println!("Captures: {}", captures.display());
    Ok(())
}

/// Turns encryption on from the menu the lock at `lock` opens, and off
/// again, in the test home's own vault: nothing is posted. The other person
/// has shared no key, so the menu waits for it.
fn turned_on_and_off(dialog: &Dialog<'_>, lock: (i32, i32)) -> Result {
    const WAITS: &str = "Waiting for their key";
    // The switch is at the end of its row, under the middle of Close.
    let switch = |lines: &[screen::Line]| -> Result<(i32, i32)> {
        let (_, close) = dialog.top(lines)?;
        let row = lines.iter().find(|line| line.text.trim() == "Encrypt").ok_or("no Encrypt in the menu")?;
        Ok((close.center().0, row.center().1))
    };
    let (_, lines) = dialog.open(lock, "encrypt-off.bmp", &["Encrypt", "Your key", "Close"])?;
    let at = switch(&lines)?;
    let (_, lines) = dialog.open(at, "encrypt-on.bmp", &[WAITS, "Your key"])?;
    // The row it adds is under the switch, which stays under the mouse.
    if (switch(&lines)?.1 - at.1).abs() > 3 {
        return Err("the Encrypt switch moved when a row was added to its menu; see encrypt-on.bmp".into());
    }
    println!("Encrypt turns on, and the menu waits for their key.");
    screen::click(dialog.window, switch(&lines)?.0, switch(&lines)?.1);
    let deadline = Instant::now() + Duration::from_secs(10);
    // Read twice: one reading of the window may miss the row that is to go.
    let mut gone = 0;
    let lines = loop {
        thread::sleep(Duration::from_secs(1));
        let shown = screen::capture(dialog.window)?;
        let path = dialog.saved(&shown, "encrypt-off-again.bmp");
        let lines = screen::read_text(&shown)?;
        gone = if dialog.shows(&lines, "Your key") && !shows(&lines, WAITS) { gone + 1 } else { 0 };
        if gone == 2 {
            break lines;
        }
        if Instant::now() > deadline {
            return Err(format!("the Encrypt switch did not turn encryption off; see {path}"));
        }
    };
    println!("The same switch turns it off.");
    let (_, close) = dialog.top(&lines)?;
    dialog.close(&close, "menu-closed.bmp")
}

/// The lock is for DMs and group DMs alone. Opens a text channel of a
/// server (read only: only its icon in the server list is clicked) and
/// checks that no button in its composer's row is the lock drawn at `lock`
/// in `dm`. A channel the account cannot write in has no composer, so the
/// servers below are tried, up to twelve: many open on an announcement
/// channel.
fn no_lock_in_a_server(phoenix: &Phoenix, captures: &Path, dm: &screen::Capture, lock: (i32, i32)) -> Result {
    /// A picture as alike as this is the same button.
    const SAME: f64 = 0.8;
    const SERVERS: usize = 12;
    // The DM's other buttons tell how alike different pictures can be.
    let (field, buttons) = composer_row(dm)?;
    let others = buttons[..buttons.len().saturating_sub(1)]
        .iter()
        .map(|&(left, right)| alike(dm, lock, dm, ((left + right) / 2, field.center().1)))
        .fold(0.0, f64::max);
    if others >= SAME {
        return Err(format!("the lock cannot be told from the DM's other buttons ({:.0}% alike)", others * 100.0));
    }

    let squeezed = |text: &str| text.chars().filter(|ch| !ch.is_whitespace()).collect::<String>().to_lowercase();
    let mut read_only = Vec::new();
    let found = visit_server_channels(phoenix, captures, "menu-server", SERVERS, |window, title| {
        thread::sleep(Duration::from_secs(3));
        let server = screen::capture(window)?;
        let path = captures.join(format!("menu-server-{}.bmp", read_only.len()));
        server.save(&path);
        let lines = screen::read_text(&server)?;
        let Some(field) = lines.iter().find(|line| squeezed(&line.text).starts_with("message#")) else {
            println!("{title} has no message box; trying the next server.");
            read_only.push(title.to_owned());
            return Ok(false);
        };
        let buttons = composer_buttons(&server, field.right + 20, field.center().1);
        if buttons.is_empty() {
            return Err(format!("no buttons beside {title}'s message box; see {}", path.display()));
        }
        let likeness: Vec<f64> = buttons
            .iter()
            .map(|&(left, right)| alike(dm, lock, &server, ((left + right) / 2, field.center().1)))
            .collect();
        if let Some(found) = likeness.iter().find(|&&likeness| likeness >= SAME) {
            return Err(format!(
                "the lock is in {title}'s composer ({:.0}% alike); see {}",
                found * 100.0,
                path.display()
            ));
        }
        let most = likeness.iter().copied().fold(0.0, f64::max);
        println!(
            "{title} has no lock: none of its {} composer buttons is like it (at most {:.0}% alike, the DM's others {:.0}%).",
            buttons.len(),
            most * 100.0,
            others * 100.0
        );
        Ok(true)
    })?;
    if !found {
        return Err(format!("no server channel opened had a message box to look beside: {read_only:?}"));
    }
    Ok(())
}

/// How alike the button pictures around `at_a` in `a` and `at_b` in `b`
/// are, 0 to 1: of the pixels drawn in either, the share drawn in both, at
/// the best of a few pixels' shift.
fn alike(a: &screen::Capture, at_a: (i32, i32), b: &screen::Capture, at_b: (i32, i32)) -> f64 {
    /// About half a button's picture, as in `composer_buttons`.
    const HALF: i32 = 9;
    const SHIFT: i32 = 2;
    let inside = |capture: &screen::Capture, (x, y): (i32, i32)| {
        x - HALF - SHIFT >= 0 && y - HALF - SHIFT >= 0 && x + HALF + SHIFT < capture.width && y + HALF + SHIFT < capture.height
    };
    if !inside(a, at_a) || !inside(b, at_b) {
        return 0.0;
    }
    // What is drawn differs from the row's colour above the picture.
    let drawn = |capture: &screen::Capture, (x, y): (i32, i32), dx: i32, dy: i32| {
        let ground = capture.pixel(x + dx, y - HALF - SHIFT);
        capture.pixel(x + dx, y + dy).iter().zip(ground).any(|(part, ground)| part.abs_diff(ground) > 40)
    };
    let mut best: f64 = 0.0;
    for sx in -SHIFT..=SHIFT {
        for sy in -SHIFT..=SHIFT {
            let (mut both, mut either) = (0u32, 0u32);
            for dy in -HALF..=HALF {
                for dx in -HALF..=HALF {
                    let in_a = drawn(a, at_a, dx, dy);
                    let in_b = drawn(b, (at_b.0 + sx, at_b.1 + sy), dx, dy);
                    both += u32::from(in_a && in_b);
                    either += u32::from(in_a || in_b);
                }
            }
            if either > 0 {
                best = best.max(f64::from(both) / f64::from(either));
            }
        }
    }
    best
}

/// A menu longer than the window: the dialog keeps to the window, its
/// heading and Close stay, and its rows scroll.
fn scrolling() -> Result {
    /// Smaller than Phoenix lets its window be, so it becomes as small as
    /// that.
    const SMALL: i32 = 400;
    let home = files::test_home("live-menu-long")?;
    let plugin = install::install_plugin(
        &files::root().join("xtask").join("fixtures").join("menu-check"),
        &home.join("plugins"),
    )?;
    set_enabled(&plugin, true)?;
    let phoenix = Phoenix::launch(&home, &[])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    let captures = home.join("captures");
    std::fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let (window, opened) = open_conversation(&phoenix, &captures, "long")?;
    let (width, height) = screen::resize(window, opened.width, SMALL);
    println!("The window is now {width} by {height}.");
    thread::sleep(Duration::from_secs(4));
    let small = screen::capture(window)?;
    small.save(&captures.join("long-small.bmp"));
    let (field, button) = lock(&small)?;
    let dialog = Dialog { window, captures: &captures, title: "Menu check" };

    let (shown, lines) = dialog.open((button, field.center().1), "long-menu.bmp", &["Close", "Group 1", "Entry 11"])?;
    let path = captures.join("long-menu.bmp").display().to_string();
    let (heading, close) = dialog.top(&lines)?;
    if heading.y < 44 {
        return Err(format!("the menu's heading is under the title bar; see {path}"));
    }
    if shows(&lines, "Last entry") {
        return Err(format!("the whole menu fits a window {height} tall, so its scrolling is not tested; see {path}"));
    }
    // The wheel over its rows brings the end into the window, under a
    // heading and a Close that have not moved.
    let (x, y) = (heading.center().0, (heading.bottom + shown.height) / 2);
    screen::scroll(window, x, y, -40);
    thread::sleep(Duration::from_secs(2));
    let scrolled = screen::capture(window)?;
    let path = dialog.saved(&scrolled, "long-scrolled.bmp");
    let lines = screen::read_text(&scrolled)?;
    let last = lines
        .iter()
        .find(|line| line.text.contains("Last entry"))
        .ok_or_else(|| format!("the wheel does not bring the end of the menu into the window; see {path}"))?;
    if last.bottom > scrolled.height - 30 {
        return Err(format!("the end of the menu is cut off at the foot of the window; see {path}"));
    }
    if shows(&lines, "Entry 11") {
        return Err(format!("the start of the menu shows though it was scrolled away; see {path}"));
    }
    let (heading_now, close_now) = dialog.top(&lines)?;
    if (heading_now.y - heading.y).abs() > 3 || (close_now.y - close.y).abs() > 3 {
        return Err(format!("the menu's heading and Close moved with its rows; see {path}"));
    }
    println!("In a window {height} tall the menu scrolls to its end under its heading.");
    screen::scroll(window, x, y, 40);
    thread::sleep(Duration::from_secs(2));
    let back = screen::capture(window)?;
    let path = dialog.saved(&back, "long-back.bmp");
    let lines = screen::read_text(&back)?;
    if !shows(&lines, "Entry 11") || shows(&lines, "Last entry") {
        return Err(format!("the wheel does not bring the start of the menu back; see {path}"));
    }
    let (_, close) = dialog.top(&lines)?;
    dialog.close(&close, "long-closed.bmp")?;
    println!("And back to its start. Close closes it.");
    println!("Captures: {}", captures.display());
    Ok(())
}

/// `live-translate`: Translate in the @Protonn test DM. Its button beside
/// the message box opens a menu whose languages are dropdowns: Spanish is
/// picked to send in and German to read in, each found by typing, and the
/// switch turned on. A line typed in English then arrives in Spanish.
/// Last, right-clicking a message offers Translate, choosing it changes
/// the message's words on screen, and Untranslate puts them back. The
/// menu for that is opened on the lines above the message box from the
/// bottom up until one offers Translate (an encrypted message does not).
/// One line is sent, to @Protonn.
pub fn translate() -> Result {
    files::build()?;
    let home = files::test_home("live-translate")?;
    let plugin = install::install_plugin(&files::root().join("native").join("plugins").join("translate"), &home.join("plugins"))?;
    set_enabled(&plugin, true)?;
    // To French: the menu changes both languages.
    let data = home.join("data").join("protonncord.translate");
    fs::create_dir_all(&data).map_err(|error| error.to_string())?;
    let saved = data.join("settings.json");
    fs::write(&saved, r#"{"provider": "google-free", "source_language": "auto", "target_language": "fr"}"#)
        .map_err(|error| error.to_string())?;
    let saved_has = |wanted: &str, what: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = fs::read_to_string(&saved).unwrap_or_default();
            if text.contains(wanted) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("Translate's menu did not save {what}: {text:?}"));
            }
            thread::sleep(Duration::from_millis(200));
        }
    };
    let phoenix = Phoenix::launch(&home, &[])?;
    println!("Started Phoenix PID {}", phoenix.pid);
    let captures = home.join("captures");
    fs::create_dir_all(&captures).map_err(|error| error.to_string())?;
    let (window, opened) = open_conversation(&phoenix, &captures, "translate")?;
    // The button beside the message box opens the menu.
    let (composer_field, composer_btn) = lock(&opened)?;
    let dialog = Dialog { window, captures: &captures, title: "Translate" };
    let (_, menu_lines) = dialog.open(
        (composer_btn, composer_field.center().1),
        "translate-chatbar-menu.bmp",
        &["Close", "Translate what I send", "Send in", "Read in"],
    )?;
    let (_, close_btn) = dialog.top(&menu_lines)?;
    crate::e2e::choose_in_row(&phoenix, window, &captures, "Send in", "span", "Spanish", "translate-send-in")?;
    saved_has("\"sent_target_language\": \"es\"", "Spanish to send in")?;
    crate::e2e::choose_in_row(&phoenix, window, &captures, "Read in", "germ", "German", "translate-read-in")?;
    saved_has("\"target_language\": \"de\"", "German to read in")?;
    crate::e2e::toggle_row(&phoenix, window, &captures, "Translate what I send", "translate-switch")?;
    saved_has("\"auto_translate\": true", "the switch turned on")?;
    thread::sleep(Duration::from_secs(1));
    let chosen = screen::capture(window)?;
    chosen.save(&captures.join("translate-chatbar-chosen.bmp"));
    let lines = screen::read_text(&chosen)?;
    for language in ["Spanish", "German"] {
        if !lines.iter().any(|line| line.text.starts_with(language)) {
            return Err(format!("the menu does not show {language} as picked; see translate-chatbar-chosen.bmp"));
        }
    }
    println!("Translate's menu picked both languages from dropdowns and turned sending on.");
    dialog.close(&close_btn, "translate-chatbar-closed.bmp")?;
    let before = phoenix_log_size();
    // What is typed in English arrives in Spanish. Phoenix shows what was
    // typed at once, and what was sent in its place when the message has
    // gone: the translation takes a moment. A send Discord refuses stays
    // as typed, in red; one more is tried, as a person would.
    let mut attempt = 0;
    let (line, sent) = 'sent: loop {
        let name = format!("translate-send-{attempt}");
        let (line, mut lines) = crate::catalogue::send_in_the_open_dm(window, &captures, &name, "good morning my friend")?;
        let stamp = line.rsplit(' ').next().unwrap_or_default().to_owned();
        let deadline = Instant::now() + Duration::from_secs(20);
        let last = loop {
            let sent = lines
                .iter()
                .filter(|shown| shown.text.contains(&stamp))
                .max_by_key(|shown| shown.y)
                .map(|shown| shown.text.to_lowercase())
                .ok_or_else(|| format!("\"{line}\" is not shown as sent; see {name}-sent.bmp"))?;
            if sent.contains("buenos") && !sent.contains("good morning") {
                break 'sent (line, sent);
            }
            if Instant::now() > deadline {
                break sent;
            }
            thread::sleep(Duration::from_secs(1));
            let shown = screen::capture(window)?;
            shown.save(&captures.join(format!("{name}-arrived.bmp")));
            lines = screen::read_text(&shown)?;
        };
        attempt += 1;
        if attempt == 2 {
            return Err(format!("the line sent reads {last:?}, not Spanish; see {name}-arrived.bmp"));
        }
        println!("{line:?} still reads {last:?}: not sent, or not translated. Sending one more.");
    };
    println!("Sent in Spanish: {line:?} arrived as {sent:?}");
    let log = phoenix.log();
    for entry in log.lines().filter(|entry| entry.contains("before it was sent") || entry.contains("[send]")) {
        println!("  {entry}");
    }
    // The translator was asked before the request started: Discord's
    // thread did not wait for it.
    if !log.contains(WAITED) {
        return Err("the message was translated in its request's poll, with Discord's thread waiting".into());
    }
    if log.contains("plugins kept a message for") {
        return Err("Translate kept the request waiting although it was asked ahead".into());
    }
    println!("It was translated off Discord's thread; Phoenix logged {} long polls meanwhile", long_polls(before));
    let opened = screen::capture(window)?;
    let field = screen::read_text(&opened)?
        .into_iter()
        .find(is_message_box)
        .ok_or_else(|| format!("the open conversation is not @{CONVERSATION}"))?;
    // Lines of words in the conversation, from the bottom up: a message's
    // text starts right of its author's picture, left of the middle.
    let words = |line: &screen::Line| line.text.split_whitespace().filter(|word| word.chars().all(char::is_alphabetic)).count() >= 2;
    let mut lines: Vec<screen::Line> = screen::read_text(&opened)?
        .into_iter()
        .filter(|line| line.y < field.y - 30 && line.y > opened.height / 8 && line.x >= field.x - 20 && line.x < opened.width / 2 && words(line))
        .collect();
    lines.sort_by_key(|line| -line.y);
    for (tried, line) in lines.iter().take(8).enumerate() {
        let (x, y) = line.center();
        screen::right_click(window, x, y);
        thread::sleep(Duration::from_millis(1200));
        let menu = screen::capture(window)?;
        menu.save(&captures.join(format!("translate-menu-{tried}.bmp")));
        let read = screen::read_text(&menu)?;
        let Some(item) = read.iter().find(|item| item.text == "Translate") else {
            println!("\"{}\" offers no Translate", line.text);
            screen::press_escape(window);
            thread::sleep(Duration::from_millis(600));
            continue;
        };
        println!("\"{}\" offers Translate", line.text);
        // The message's lines: the one clicked, and those under it within
        // a line or two.
        let band = |lines: &[screen::Line]| -> Vec<String> {
            lines.iter().filter(|other| other.y >= line.y - 10 && other.y <= line.y + 60 && other.x >= field.x - 20 && other.x < opened.width * 2 / 3).map(|other| other.text.clone()).collect()
        };
        let before = band(&screen::read_text(&opened)?);
        let (x, y) = item.center();
        screen::click(window, x, y);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            thread::sleep(Duration::from_secs(1));
            let shown = screen::capture(window)?;
            let now = screen::read_text(&shown)?;
            if band(&now) != before {
                shown.save(&captures.join("translate-done.bmp"));
                let translated = band(&now);
                println!("Translated: {before:?} now reads {translated:?}");
                // Untranslate puts the message's own words back.
                let first = now.iter().find(|other| translated.contains(&other.text)).ok_or("the translation is not on screen")?;
                let (x, y) = first.center();
                screen::right_click(window, x, y);
                thread::sleep(Duration::from_millis(1200));
                let menu = screen::capture(window)?;
                menu.save(&captures.join("translate-untranslate.bmp"));
                let (x, y) = screen::read_text(&menu)?
                    .into_iter()
                    .find(|item| item.text == "Untranslate")
                    .ok_or_else(|| format!("a translated message offers no Untranslate; see {}", captures.join("translate-untranslate.bmp").display()))?
                    .center();
                screen::click(window, x, y);
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    thread::sleep(Duration::from_secs(1));
                    let shown = screen::capture(window)?;
                    if band(&screen::read_text(&shown)?) == before {
                        println!("Untranslate put {before:?} back.");
                        return Ok(());
                    }
                    if Instant::now() > deadline {
                        shown.save(&captures.join("translate-untranslated.bmp"));
                        return Err(format!(
                            "Untranslate left the translation; see {}",
                            captures.join("translate-untranslated.bmp").display()
                        ));
                    }
                }
            }
            if Instant::now() > deadline {
                shown.save(&captures.join("translate-unchanged.bmp"));
                let log = phoenix.log();
                for entry in log.lines().filter(|entry| entry.contains("translat")) {
                    println!("  {entry}");
                }
                return Err(format!(
                    "Translate left \"{}\" as it was; see {}",
                    line.text,
                    captures.join("translate-unchanged.bmp").display()
                ));
            }
        }
    }
    Err(format!("no message in the last eight lines offers Translate; see {}", captures.display()))
}
