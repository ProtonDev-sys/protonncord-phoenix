//! SplitLargeMessages: Equicord's plugin of the same name for Phoenix. A
//! message longer than Discord allows is sent in parts: the first in place
//! of the message, the rest after it, a moment apart. Phoenix refuses such a
//! message before it is sent; the host's `long-messages` tweak lets it
//! through to the send hook that splits it.

use protoncord_phoenix_api::{
    DENIED, Dialog, DialogOutcome, Host, LogLevel, PcStr, Plugin, Status, TWEAK_LONG_MESSAGES, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::edit_content;
use std::{ffi::c_void, sync::Arc, time::Duration};

const TITLE: &str = "SplitLargeMessages";
const DESCRIPTION: &str = "Sends a message longer than Discord allows in parts.";
/// Discord's limits, in UTF-16 units, without and with Nitro.
const LIMIT: usize = 2000;
const NITRO_LIMIT: usize = 4000;
/// The fewest and most seconds between parts.
const SHORTEST_WAIT: f64 = 0.5;
const LONGEST_WAIT: f64 = 10.0;

const OPTIONS: &[Opt] = &[
    Opt::section("Splitting", ""),
    Opt::switch("lines", "At line ends first", "Off, at spaces first; either way a part may end mid-word only when it has to", true),
    Opt::switch("nitro", "Nitro's limit", "Parts of up to 4000 characters, which Discord allows with Nitro", false),
    Opt::text("wait", "Seconds between parts", "From 0.5 to 10", "1"),
];

/// Where `text`'s first part ends, as a byte index: within `limit` UTF-16
/// units, after the last line end (with `lines`) or space in that much, or
/// at the limit if there is none.
fn split_at(text: &str, limit: usize, lines: bool) -> usize {
    let mut units = 0;
    let mut end = text.len();
    for (index, c) in text.char_indices() {
        if units + c.len_utf16() > limit {
            end = index;
            break;
        }
        units += c.len_utf16();
    }
    let head = &text[..end];
    let after = |boundary: char| head.rfind(boundary).filter(|&at| at > 0).map(|at| at + boundary.len_utf8());
    let found = if lines { after('\n').or_else(|| after(' ')) } else { after(' ') };
    found.unwrap_or(end).max(head.chars().next().map_or(0, char::len_utf8))
}

/// `text` in parts of at most `limit` UTF-16 units each.
pub fn split(text: &str, limit: usize, lines: bool) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text;
    while rest.encode_utf16().count() > limit {
        let at = split_at(rest, limit, lines);
        parts.push(rest[..at].to_owned());
        rest = &rest[at..];
    }
    if !rest.is_empty() {
        parts.push(rest.to_owned());
    }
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
                if content.encode_utf16().count() <= limit {
                    return None;
                }
                let mut parts = split(content, limit, options.on("lines"));
                rest = parts.split_off(1);
                parts.pop()
            })?;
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

    fn units(text: &str) -> usize {
        text.encode_utf16().count()
    }

    #[test]
    fn splits_only_what_is_too_long() {
        assert_eq!(split("short", LIMIT, true), ["short"]);
        let exactly = "a".repeat(LIMIT);
        assert_eq!(split(&exactly, LIMIT, true), [exactly.clone()]);
        // One character over: a word of its own goes on.
        let over = format!("{} b", "a".repeat(LIMIT - 1));
        assert_eq!(split(&over, LIMIT, true), [format!("{} ", "a".repeat(LIMIT - 1)), "b".to_owned()]);
    }

    #[test]
    fn prefers_line_ends_then_spaces() {
        let text = format!("{}\n{} {}", "a".repeat(10), "b".repeat(5), "c".repeat(10));
        assert_eq!(split(&text, 20, true), [format!("{}\n", "a".repeat(10)), format!("{} {}", "b".repeat(5), "c".repeat(10))]);
        assert_eq!(split(&text, 20, false)[0], format!("{}\n{} ", "a".repeat(10), "b".repeat(5)));
        // No boundary: at the limit.
        assert_eq!(split(&"x".repeat(45), 20, true).iter().map(String::len).collect::<Vec<_>>(), [20, 20, 5]);
    }

    #[test]
    fn counts_as_discord_does_and_keeps_characters_whole() {
        // Each emoji is two UTF-16 units.
        let text = "😀".repeat(1500);
        let parts = split(&text, LIMIT, true);
        assert_eq!(parts.concat(), text);
        assert!(parts.iter().all(|part| units(part) <= LIMIT));
        assert_eq!(units(&parts[0]), LIMIT);
        let odd = format!("a{}", "😀".repeat(10));
        let parts = split(&odd, 4, true);
        assert_eq!(parts.concat(), odd);
        assert!(parts.iter().all(|part| units(part) <= 4 && !part.is_empty()));
    }

    #[test]
    fn every_part_fits_and_nothing_is_lost() {
        let text = "The quick brown fox jumps over the lazy dog.\n".repeat(150);
        for lines in [true, false] {
            let parts = split(&text, LIMIT, lines);
            assert_eq!(parts.concat(), text);
            assert!(parts.iter().all(|part| units(part) <= LIMIT));
        }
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
