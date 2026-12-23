//! Timezones: Vencord's plugin of the same name for Phoenix. Beside the
//! time on a message's author line goes the time it was where its author
//! lives, for the people you give a time zone: on the page, where each has
//! a row, after picking them there or in their own menu.
//!
//! Zones an earlier version had typed as `name = UTC+5:30` are used still:
//! see the kit's `people`.

mod zones;

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{
    header::{Decoration, Moment},
    people::{Found, People},
};
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

const TITLE: &str = "Timezones";
const DESCRIPTION: &str = "Shows what time it was for the author of a message.";
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// An hour as a 12-hour clock has it.
fn half(hour: u32) -> u32 {
    if hour.is_multiple_of(12) { 12 } else { hour % 12 }
}

/// Whether `time`, as Discord wrote the moment `here`, is on a 12-hour
/// clock. `None` when it cannot be told: `Yesterday at 9:05` may be either.
fn twelve_hour(time: &str, here: &Moment) -> Option<bool> {
    let mut numbers = Vec::new();
    for (at, digit) in time.char_indices().filter(|(_, letter)| letter.is_ascii_digit()) {
        match numbers.last_mut() {
            Some((start, end)) if *end == at && at - *start < 4 => *end = at + digit.len_utf8(),
            _ => numbers.push((at, at + 1)),
        }
    }
    let half = half(here.hour);
    let read = |(start, end): (usize, usize)| time[start..end].parse::<u32>().ok();
    // The hour and the minute, and not a date before them.
    let (hour, minutes) = numbers.windows(2).rev().map(|pair| (pair[0], pair[1])).find(|&(hour, minutes)| {
        read(minutes) == Some(here.minute) && read(hour).is_some_and(|hour| hour == here.hour || hour == half)
    })?;
    if here.hour != half {
        return Some(read(hour) == Some(half));
    }
    if time[hour.0..hour.1].starts_with('0') {
        return Some(false);
    }
    // The "AM" after it, in any language.
    time[minutes.1..].chars().any(char::is_alphabetic).then_some(true)
}

/// The author line's time with the author's own after it, and their day
/// where that is another.
fn with_their_time(found: &Found, twelve: &AtomicBool) -> Option<String> {
    let line = &found.line;
    if found.value.is_empty() {
        return Some(format!("{} · time zone not set", line.time));
    }
    let theirs = zones::there(&found.value, line.message.timestamp)?;
    let here = Moment::at(line.message.timestamp, line.utc_offset);
    if let Some(told) = twelve_hour(&line.time, &here) {
        twelve.store(told, Relaxed);
    }
    let day = if theirs.day == here.day { String::new() } else { format!("{} ", WEEKDAYS[theirs.weekday as usize % 7]) };
    let clock = if twelve.load(Relaxed) {
        format!("{}:{:02} {}", half(theirs.hour), theirs.minute, if theirs.hour < 12 { "AM" } else { "PM" })
    } else {
        format!("{:02}:{:02}", theirs.hour, theirs.minute)
    };
    Some(format!("{} · {day}{clock}", line.time))
}

struct Shared {
    host: Host,
    options: Options,
    people: People,
}

impl Shared {
    fn show(&self) -> Result<(), Status> {
        let rows = self.people.rows("Show Their Time", |id, title, value| {
            let (options, chosen) = zones::listed(value);
            Row::Choice { id, title, subtitle: String::new(), options, chosen }
        });
        self.options.set_rows(rows, Vec::new())
    }

    fn event(&self, id: &str, value: u8) {
        if let Some(changed) = self.people.set(self.options.settings(), id, |_| String::new(), || zones::picked(value)) {
            let _ = self.show();
            if changed && let Ok(header) = self.host.header() {
                let _ = header.refresh();
            }
        }
    }
}

struct Timezones {
    shared: Arc<Shared>,
}

impl Plugin for Timezones {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, &[])?, people: People::load(host, "zones", true) };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        let settings = shared.options.settings();
        settings.publish_page(TITLE, DESCRIPTION)?;
        shared.show()?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { settings.set_handler(Some(on_event), user)? };
        let decorating = Arc::clone(shared);
        // Remembered from one line to the next, for those that do not tell.
        let twelve = AtomicBool::new(false);
        shared.host.header()?.set(move |line| {
            let found = decorating.people.of(line.json)?;
            if found.met {
                let _ = decorating.show();
            }
            Decoration::time(with_their_time(&found, &twelve)?).answer()
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
        }
    });
}

export_plugin! {
    type: Timezones,
    id: "protonncord.timezones",
    name: "Timezones",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::header::Headed;

    const SENT: u64 = 1_730_000_000_000; // Sunday, 03:33 UTC

    fn shown(time: &str, utc_offset: i32, zone: &str) -> Option<String> {
        let mut line = Headed { time: time.into(), utc_offset, ..Headed::default() };
        line.message.timestamp = SENT;
        with_their_time(&Found { line, value: zone.into(), met: false }, &AtomicBool::new(false))
    }

    #[test]
    fn their_time_goes_after_the_time() {
        assert_eq!(shown("04:33", 60, "India").as_deref(), Some("04:33 · 09:03"));
        assert_eq!(shown("4:33 AM", 60, "India").as_deref(), Some("4:33 AM · 9:03 AM"));
        // What an earlier version kept.
        assert_eq!(shown("04:33", 60, "UTC+5:30").as_deref(), Some("04:33 · 09:03"));
        assert_eq!(shown("04:33", 60, "+1").as_deref(), Some("04:33 · 04:33"));
        // Their day, where it is another.
        assert_eq!(shown("Yesterday at 4:33 AM", 60, "US: Pacific (Los Angeles)").as_deref(), Some("Yesterday at 4:33 AM · Sat 8:33 PM"));
        assert_eq!(shown("04:33", 60, "").as_deref(), Some("04:33 · time zone not set"));
        assert_eq!(shown("04:33", 60, "Atlantis"), None);
    }

    #[test]
    fn the_clock_is_discords() {
        let at = |hour, minute| Moment { hour, minute, ..Moment::at(0, 0) };
        assert_eq!(twelve_hour("Today at 4:33 PM", &at(16, 33)), Some(true));
        assert_eq!(twelve_hour("Today at 16:33", &at(16, 33)), Some(false));
        assert_eq!(twelve_hour("27/10/2024 00:05", &at(0, 5)), Some(false));
        assert_eq!(twelve_hour("10/27/2024 12:05 AM", &at(0, 5)), Some(true));
        assert_eq!(twelve_hour("09:05", &at(9, 5)), Some(false));
        assert_eq!(twelve_hour("9:05 a. m.", &at(9, 5)), Some(true));
        assert_eq!(twelve_hour("Yesterday at 9:05", &at(9, 5)), None);
        // Another plugin's words in its place.
        assert_eq!(twelve_hour("5 minutes ago", &at(9, 5)), None);
        assert_eq!(twelve_hour("", &at(9, 5)), None);
    }
}
