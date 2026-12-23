//! SendTimestamps: Vencord's plugin of the same name for Phoenix. A time
//! written in backticks, such as `` `18:30` `` or `` `6:30 pm` ``, is sent
//! as a Discord timestamp for the next time the clock shows it where the
//! user is, so everyone reads it in their own time zone. A button beside
//! the message box asks for a time, `tomorrow 9:00` or `25 Dec`, and puts it
//! there in a format the user picks.

mod when;

use protoncord_phoenix_api::{
    COMPOSER_EVENT_ID, COMPOSER_NEUTRAL, Dialog, DialogOutcome, Host, LogLevel, PcStr, Plugin, Settings,
    Status, export_plugin,
};
use std::ffi::c_void;
use protonncord_plugin_kit::edit_content;
use regex::{Captures, Regex};
use std::sync::LazyLock;
use when::When;

static TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)`(\d{1,2}):(\d{2}) ?([ap]m)?`").expect("the time pattern is valid"));

/// `text` with each time in backticks made a timestamp; `next` gives the
/// Unix time of the next time the clock shows a minute of the day.
fn stamped(text: &str, next: impl Fn(i64) -> Option<i64>) -> String {
    TIME.replace_all(text, |found: &Captures| {
        when::minute(&found[1], &found[2], found.get(3).map(|half| half.as_str()))
            .and_then(&next)
            .map_or_else(|| found[0].to_owned(), |unix| format!("<t:{unix}:t>"))
    })
    .into_owned()
}

/// The Unix time of the next time the local clock shows `minute`.
fn next_local(minute: i64) -> Option<i64> {
    when::unix(when::next(minute, when::on_the_clock(now_unix())?))
}

/// The time typed in the button's window: the Unix time, and how the
/// user's clock shows it.
fn typed(text: &str) -> Option<(i64, String)> {
    let now = now_unix();
    let unix = match when::read(text, when::on_the_clock(now)?)? {
        When::At(local) => when::unix(local)?,
        When::In(seconds) => now + seconds,
    };
    Some((unix, when::written(when::on_the_clock(unix)?)))
}

/// The formats the button offers: each button's label and Discord's
/// letter for it.
const FORMATS: [(&str, char); 4] = [("Time", 't'), ("Date", 'd'), ("Date and time", 'f'), ("Relative", 'R')];

/// The timestamp for `unix` in the format at `index` of `FORMATS`.
fn timestamp(unix: i64, index: usize) -> Option<String> {
    FORMATS.get(index).map(|&(_, style)| format!("<t:{unix}:{style}>"))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

struct SendTimestamps {
    host: Host,
    settings: Settings,
}

impl SendTimestamps {
    /// Asks for a time and the format to use, then puts it in the message
    /// box of `channel`.
    fn insert(&self, channel: u64) -> Result<(), Status> {
        let desktop = self.host.desktop()?;
        let mut title = "When? Such as now, 18:30 or tomorrow 9:00";
        let (unix, shown) = loop {
            let Some(text) = desktop.ask(title, "Next", None)? else { return Ok(()) };
            match typed(&text) {
                Some(time) => break time,
                None => title = "Not a time. Try 18:30, tomorrow 9:00 or 25 Dec",
            }
        };
        let labels = FORMATS.map(|(label, _)| label);
        let dialog = Dialog {
            title: "Timestamp",
            body: &format!("{shown}. Everyone sees it in their own time zone."),
            markdown: false,
            buttons: &labels,
            image: None,
            active: None,
        };
        let DialogOutcome::Button(index) = desktop.show(&dialog)? else { return Ok(()) };
        let Some(text) = timestamp(unix, index) else { return Ok(()) };
        self.host.send_hooks()?.insert_text(channel, &text)?;
        self.host.log(LogLevel::INFO, "put a timestamp in the message box");
        Ok(())
    }
}

impl Plugin for SendTimestamps {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, settings: host.settings()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.settings.publish_page(
            "SendTimestamps",
            "A time in backticks, such as `18:30` or `6:30 pm`, is sent as one everyone sees in their own time zone.",
        )?;
        let user: *mut c_void = (self as *mut Self).cast();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_event), user)? };
        let _ = self.settings.set_composer_icon("Calendar");
        let _ = self.settings.set_composer(0, COMPOSER_NEUTRAL, "Put a timestamp in the message box");
        self.host.send_hooks()?.set(|outgoing| {
            if outgoing.message != 0 || !outgoing.body.contains('`') {
                return None;
            }
            edit_content(outgoing.body, |content| Some(stamped(content, next_local)))
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, channel: u64, _value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<SendTimestamps>() };
        if unsafe { id.as_str() } == Ok(COMPOSER_EVENT_ID)
            && let Err(status) = plugin.insert(channel)
        {
            plugin.host.log(LogLevel::WARN, &format!("could not put the timestamp in the message box: {status}"));
        }
    });
}

export_plugin! {
    type: SendTimestamps,
    id: "protonncord.send-timestamps",
    name: "SendTimestamps",
    version: "0.1.0",
    capabilities: ["send", "settings", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_in_backticks_become_timestamps() {
        let next = |minute: i64| Some(minute);
        assert_eq!(stamped("at `18:30` ok", next), "at <t:1110:t> ok");
        assert_eq!(stamped("`6:05 pm` and `6:05AM`", next), "<t:1085:t> and <t:365:t>");
        assert_eq!(stamped("`12:00 am` `12:00 pm`", next), "<t:0:t> <t:720:t>");
        assert_eq!(stamped("`25:00` `13:00 pm` `9:60` 18:30", next), "`25:00` `13:00 pm` `9:60` 18:30");
    }

    #[test]
    fn the_button_makes_each_format() {
        let made: Vec<String> = (0..FORMATS.len()).filter_map(|index| timestamp(1_800_000_000, index)).collect();
        assert_eq!(made, ["<t:1800000000:t>", "<t:1800000000:d>", "<t:1800000000:f>", "<t:1800000000:R>"]);
        assert_eq!(timestamp(1, FORMATS.len()), None);
        assert!(now_unix() > 1_700_000_000);
    }

    #[test]
    fn the_next_time_is_within_a_day() {
        let now = now_unix();
        for minute in [0, 12 * 60 + 30, 24 * 60 - 1] {
            let next = next_local(minute).unwrap();
            assert!(next > now && next <= now + 86_400 + 3_600, "{minute} -> {next}, now {now}");
        }
        assert!(typed("now").is_some_and(|(unix, _)| unix - now < 60));
        assert!(typed("tomorrow 9:00").is_some_and(|(unix, shown)| unix > now && shown.ends_with(", 09:00")));
        assert_eq!(typed("one day"), None);
    }
}
