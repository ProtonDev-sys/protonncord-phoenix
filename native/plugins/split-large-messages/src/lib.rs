//! SplitLargeMessages: Equicord's plugin of the same name for Phoenix. A
//! message longer than Discord allows is sent in parts: the first in place
//! of the message, the rest after it, a moment apart. A code block that goes
//! on in the next part is closed and opened again. Phoenix refuses such a
//! message before it is sent; the host's `long-messages` tweak lets it
//! through to the send hook that splits it.

use protoncord_phoenix_api::{
    DENIED, Dialog, DialogOutcome, Host, LogLevel, MAX_POST_TEXT, PcStr, Plugin, Status, TWEAK_LONG_MESSAGES, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    edit_content,
    text::{LIMIT, NITRO_LIMIT, units},
};
use std::{ffi::c_void, sync::Arc, time::Duration};

const TITLE: &str = "SplitLargeMessages";
const DESCRIPTION: &str = "Sends a message longer than Discord allows in parts.";
/// The fewest and most seconds between parts.
const SHORTEST_WAIT: f64 = 0.5;
const LONGEST_WAIT: f64 = 10.0;

const OPTIONS: &[Opt] = &[
    Opt::switch("nitro", "I have Nitro", "", false),
    Opt::slider("wait", "Pause between parts", (SHORTEST_WAIT, LONGEST_WAIT, 0.5), "s", "1"),
];

const FENCE: &str = "```";
/// What closes a code block at the end of a part.
const CLOSE: &str = "\n```";

/// Where `text` is `most` UTF-16 units or `most_bytes` long, as a byte
/// index: after one character at least.
fn full_at(text: &str, most: usize, most_bytes: usize) -> usize {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        units += c.len_utf16();
        if index > 0 && (units > most || index + c.len_utf8() > most_bytes) {
            return index;
        }
    }
    text.len()
}

/// Where `text`'s first part ends, as a byte index: before it is full,
/// after the last line end if that is past the middle, else after the last
/// space or line end, else where it is full.
fn split_at(text: &str, most: usize, most_bytes: usize) -> usize {
    let end = full_at(text, most, most_bytes);
    let after = |boundary: &[char]| text[..end].rfind(boundary).filter(|&at| at > 0).map(|at| at + 1);
    after(&['\n']).filter(|&at| at > end / 2).or_else(|| after(&[' ', '\n'])).unwrap_or(end)
}

/// The code block `part` ends inside of: where it starts, and the line that
/// opens it.
fn open_block(part: &str) -> Option<(usize, String)> {
    let fences: Vec<usize> = part.match_indices(FENCE).map(|(at, _)| at).collect();
    if fences.len().is_multiple_of(2) {
        return None;
    }
    let at = *fences.last()?;
    // What follows the marks names a language when nothing else is on the
    // line. No language's name is long.
    let language = part[at + FENCE.len()..].split_once('\n').map_or("", |(line, _)| line);
    let named = language.len() <= 20 && !language.contains(char::is_whitespace);
    Some((at, format!("{FENCE}{}\n", if named { language } else { "" })))
}

/// `text` in parts of at most `limit` UTF-16 units each. The first goes in
/// place of the message; the rest are posted, which takes no more than
/// `MAX_POST_TEXT` bytes at a time.
fn split(text: &str, limit: usize) -> Vec<String> {
    let room_to_close = if text.contains(FENCE) { CLOSE.len() } else { 0 };
    let mut parts: Vec<String> = Vec::new();
    // The line that opens again the block the part before ended in.
    let mut opened = String::new();
    let mut rest = text;
    loop {
        let most = limit - units(&opened);
        let most_bytes = if parts.is_empty() { usize::MAX } else { MAX_POST_TEXT - opened.len() };
        if units(rest) <= most && rest.len() <= most_bytes {
            parts.push(format!("{opened}{rest}"));
            break;
        }
        let (most, most_bytes) = (most - room_to_close, most_bytes - room_to_close);
        let mut at = split_at(rest, most, most_bytes);
        if open_block(&rest[..at]).is_some_and(|(start, opening)| start == 0 && rest[..at].trim() == opening.trim()) {
            // The line after the one that opens a block is longer than a
            // part: it is cut, or this would be a block of nothing.
            at = full_at(rest, most, most_bytes);
        }
        let mut part = format!("{opened}{}", &rest[..at]);
        // Marks nothing closes are no block.
        let block = open_block(&part).filter(|_| rest[at..].contains(FENCE));
        match block {
            // The block ends right here.
            Some(_) if rest[at..].starts_with(FENCE) => {
                part.push_str(FENCE);
                at += FENCE.len();
                opened.clear();
            }
            // It has only begun, so it goes in the next part whole.
            Some((start, opening)) if start > opened.len() && part[start..].trim() == opening.trim() => {
                at = start - opened.len();
                part.truncate(start);
                opened.clear();
            }
            Some((_, opening)) => {
                part.truncate(part.trim_end_matches('\n').len());
                part.push_str(CLOSE);
                opened = opening;
            }
            None => opened.clear(),
        }
        parts.push(part);
        rest = &rest[at..];
    }
    // Discord takes no message of spaces alone.
    parts.retain(|part| !part.trim().is_empty());
    parts
}

/// The seconds between parts a saved setting asks for.
fn wait(saved: &str) -> Duration {
    let seconds = saved.trim().trim_end_matches('s').trim().parse::<f64>().unwrap_or(1.0);
    Duration::from_secs_f64(if seconds.is_finite() { seconds.clamp(SHORTEST_WAIT, LONGEST_WAIT) } else { 1.0 })
}

struct SplitLargeMessages {
    host: Host,
    options: Arc<Options>,
}

/// Posts `parts` in `channel` one after another, `gap` apart; if one cannot
/// be sent, offers the rest to copy.
fn post_rest(host: Host, channel: u64, parts: Vec<String>, gap: Duration) {
    let total = parts.len() + 1;
    let actions = match host.actions() {
        Ok(actions) => actions,
        Err(status) => {
            host.log(LogLevel::WARN, &format!("cannot send the rest of a long message: status {status}"));
            return;
        }
    };
    for (index, part) in parts.iter().enumerate() {
        std::thread::sleep(gap);
        match actions.post(channel, part, 0, 0) {
            Ok(_) => {}
            Err(status) => {
                let why = if status == DENIED { "it is not allowed there" } else { "Discord refused it" };
                host.log(LogLevel::WARN, &format!("sent {} of {total} parts of a long message: {why}", index + 1));
                offer_rest(host, index + 1, total, &parts[index..].concat());
                return;
            }
        }
    }
    host.log(LogLevel::INFO, &format!("sent a long message in {total} parts"));
}

/// Says how much was sent and offers the rest to copy.
fn offer_rest(host: Host, sent: usize, total: usize, rest: &str) {
    let Ok(desktop) = host.desktop() else { return };
    let body = format!("Only {sent} of the {total} parts were sent. Slow mode, or Discord's limit on how fast messages go, may have stopped the rest.");
    let dialog = Dialog { title: "Not all of it was sent", body: &body, markdown: false, buttons: &["Copy the rest"], image: None, active: None };
    if desktop.show(&dialog) == Ok(DialogOutcome::Button(0)) {
        let _ = desktop.set_clipboard_text(rest);
    }
}

impl Plugin for SplitLargeMessages {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, options) = (self.host, Arc::clone(&self.options));
        self.host.send_hooks()?.set(move |outgoing| {
            // Only new messages: an edit cannot become several.
            if outgoing.message != 0 {
                return None;
            }
            let limit = if options.on("nitro") { NITRO_LIMIT } else { LIMIT };
            let mut rest = Vec::new();
            let body = edit_content(outgoing.body, |content| {
                if units(content) <= limit {
                    return None;
                }
                let mut parts = split(content, limit).into_iter();
                let first = parts.next();
                rest = parts.collect();
                first
            })?;
            if rest.is_empty() {
                return Some(body);
            }
            let (channel, gap) = (outgoing.channel, wait(&options.text("wait")));
            // Detached: dropping the handle would cancel the task.
            match host.tasks().and_then(|tasks| tasks.spawn(move || post_rest(host, channel, rest, gap))) {
                Ok(task) => task.detach(),
                Err(_) => {
                    host.log(LogLevel::WARN, "cannot send the rest of a long message");
                    return None;
                }
            }
            Some(body)
        })?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_LONG_MESSAGES)
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<SplitLargeMessages>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: SplitLargeMessages,
    id: "protonncord.split-large-messages",
    name: "SplitLargeMessages",
    version: "0.1.0",
    capabilities: ["send", "actions", "client", "tasks", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_only_what_is_too_long() {
        assert_eq!(split("short", LIMIT), ["short"]);
        let exactly = "a".repeat(LIMIT);
        assert_eq!(split(&exactly, LIMIT), [exactly.as_str()]);
        // One character over: a word of its own goes on.
        let over = format!("{} b", "a".repeat(LIMIT - 1));
        assert_eq!(split(&over, LIMIT), [format!("{} ", "a".repeat(LIMIT - 1)), "b".to_owned()]);
    }

    #[test]
    fn prefers_line_ends_then_spaces() {
        let text = format!("{}\n{} {}", "a".repeat(12), "b".repeat(5), "c".repeat(10));
        assert_eq!(split(&text, 20), [format!("{}\n", "a".repeat(12)), format!("{} {}", "b".repeat(5), "c".repeat(10))]);
        // A line end near the start would leave most of the part empty.
        assert_eq!(split("a\nbbbbbbbbbb cccccccccc", 20), ["a\nbbbbbbbbbb ", "cccccccccc"]);
        // No boundary: at the limit.
        assert_eq!(split(&"x".repeat(45), 20).iter().map(String::len).collect::<Vec<_>>(), [20, 20, 5]);
    }

    #[test]
    fn a_block_of_one_long_line_is_cut_in_the_line() {
        let parts = split(&format!("```\n{}\n```", "a".repeat(50)), 30);
        assert!(parts.iter().all(|part| part.contains('a') && units(part) <= 30), "{parts:?}");
        assert_eq!(parts.concat().matches('a').count(), 50);
    }

    #[test]
    fn counts_as_discord_does_and_keeps_characters_whole() {
        // Each emoji is two UTF-16 units and four bytes.
        let text = "😀".repeat(2500);
        let parts = split(&text, LIMIT);
        assert_eq!(parts.concat(), text);
        assert_eq!(parts.iter().map(|part| units(part)).collect::<Vec<_>>(), [2000, 2000, 1000]);
        let odd = format!("a{}", "😀".repeat(10));
        let parts = split(&odd, 4);
        assert_eq!(parts.concat(), odd);
        assert!(parts.iter().all(|part| units(part) <= 4 && !part.is_empty()));
    }

    #[test]
    fn what_is_posted_is_no_longer_than_the_host_takes() {
        // Three bytes each: 2000 of them are 6000.
        let text = "語".repeat(6000);
        let parts = split(&text, LIMIT);
        assert_eq!(parts.concat(), text);
        assert_eq!(units(&parts[0]), LIMIT);
        assert!(parts[1..].iter().all(|part| part.len() <= MAX_POST_TEXT && part.len() > MAX_POST_TEXT - 3 || part == &parts[parts.len() - 1]));
    }

    #[test]
    fn every_part_fits_and_nothing_is_lost() {
        let text = "The quick brown fox jumps over the lazy dog.\n".repeat(150);
        let parts = split(&text, LIMIT);
        assert_eq!(parts.concat(), text);
        assert!(parts.iter().all(|part| units(part) <= LIMIT));
        // Spaces alone are no message.
        assert_eq!(split(&format!("{}{}", "a".repeat(20), " ".repeat(30)), 20), ["a".repeat(20)]);
    }

    #[test]
    fn a_code_block_goes_on_in_the_next_part() {
        let text = format!("look:\n```rust\n{}```\nthat is it", "let x = 1;\n".repeat(8));
        let parts = split(&text, 60);
        assert!(parts.len() > 2, "{parts:?}");
        assert!(parts.iter().all(|part| units(part) <= 60 && part.matches(FENCE).count() % 2 == 0), "{parts:?}");
        assert!(parts[1].starts_with("```rust\nlet x = 1;\n") && parts[1].ends_with("let x = 1;\n```"), "{parts:?}");
        assert_eq!(parts.concat().matches("let x = 1;").count(), 8);
        // It is not cut off from the line that opens it, nor closed twice.
        assert_eq!(split("aaaaaaaaaaaaaaaaaaaa\n```rs\nbbbbbbbbbbbbbbbb\n```", 32), ["aaaaaaaaaaaaaaaaaaaa\n", "```rs\nbbbbbbbbbbbbbbbb\n```"]);
        assert_eq!(split("```\naaaaaaaaaaaaaaaa\n```\nbbbbbbbbbbbb", 26), ["```\naaaaaaaaaaaaaaaa\n```", "\nbbbbbbbbbbbb"]);
        // Marks nothing closes are text.
        assert_eq!(split("a ``` bbbbbbbbbb cccccccccc", 20), ["a ``` ", "bbbbbbbbbb ", "cccccccccc"]);
    }

    #[test]
    fn reads_the_wait() {
        assert_eq!(wait("1"), Duration::from_secs(1));
        assert_eq!(wait("2.5 s"), Duration::from_millis(2500));
        assert_eq!(wait("0"), Duration::from_millis(500));
        assert_eq!(wait("99"), Duration::from_secs(10));
        assert_eq!(wait("soon"), Duration::from_secs(1));
    }
}
