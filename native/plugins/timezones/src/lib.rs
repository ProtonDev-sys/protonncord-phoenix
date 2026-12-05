//! Timezones: Vencord's plugin of the same name for Phoenix. Beside the
//! time on a message's author line goes the time it was where its author
//! lives, for the users you give a time zone.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::header::{Decoration, Headed, Moment, assigned, assignments, headed};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Time zones", ""),
    Opt::text(
        "zones",
        "Users and time zones",
        "User ID, username or display name, then = and an offset from UTC, e.g. 123456789012345678=UTC+5:30. Separate them with commas",
        "",
    ),
    Opt::switch("twelve_hour", "12-hour clock", "Write their time as 3:04 PM", false),
];

/// An offset from UTC, `UTC+5:30`, `+05:30`, `-8` or `UTC`, in minutes.
fn parse_offset(text: &str) -> Option<i32> {
    let text = text.trim();
    let text = text.strip_prefix("UTC").or_else(|| text.strip_prefix("GMT")).unwrap_or(text).trim();
    if text.is_empty() {
        return Some(0);
    }
    let (sign, rest) = match text.as_bytes()[0] {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let (hours, minutes) = rest.split_once(':').unwrap_or((rest, "0"));
    let (hours, minutes): (i32, i32) = (hours.trim().parse().ok()?, minutes.trim().parse().ok()?);
    (hours <= 14 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}

/// `UTC+5:30` for 330.
fn zone_name(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    match offset.abs() % 60 {
        0 => format!("UTC{sign}{}", offset.abs() / 60),
        minutes => format!("UTC{sign}{}:{minutes:02}", offset.abs() / 60),
    }
}

/// The author line's time with the author's own after it.
fn with_their_time(line: &Headed, zones: &str, twelve_hour: bool) -> Option<String> {
    let offset = parse_offset(assigned(&assignments(zones), line)?)?;
    let moment = Moment::at(line.message.timestamp, offset);
    let theirs = if twelve_hour {
        let hour = match moment.hour % 12 {
            0 => 12,
            hour => hour,
        };
        format!("{hour}:{:02} {}", moment.minute, if moment.hour < 12 { "AM" } else { "PM" })
    } else {
        format!("{:02}:{:02}", moment.hour, moment.minute)
    };
    Some(format!("{} · {theirs} {}", line.time, zone_name(offset)))
}

struct Timezones {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for Timezones {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("Timezones", "Shows what time it was for the author of a message.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.header()?.set(move |line| {
            let line = headed(line.json)?;
            Decoration::time(with_their_time(&line, &options.text("zones"), options.on("twelve_hour"))?).answer()
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<Timezones>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(header) = plugin.host.header()
        {
            let _ = header.refresh();
        }
    });
}

export_plugin! {
    type: Timezones,
    id: "protonncord.timezones",
    name: "Timezones",
    version: "0.1.0",
    capabilities: ["header", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_read() {
        assert_eq!(parse_offset("UTC+5:30"), Some(330));
        assert_eq!(parse_offset("-08:00"), Some(-480));
        assert_eq!(parse_offset("GMT"), Some(0));
        assert_eq!(parse_offset("+3"), Some(180));
        assert_eq!(parse_offset("Europe/London"), None);
        assert_eq!(parse_offset("+25"), None);
        assert_eq!(zone_name(330), "UTC+5:30");
        assert_eq!(zone_name(-480), "UTC-8");
    }

    #[test]
    fn their_time_goes_after_the_time() {
        let mut line = Headed::default();
        line.message.author.id = 56;
        line.message.timestamp = 1_730_000_000_000; // 03:33 UTC
        line.time = "04:33".into();
        assert_eq!(with_their_time(&line, "56=UTC+5:30", false).as_deref(), Some("04:33 · 09:03 UTC+5:30"));
        assert_eq!(with_their_time(&line, "56=-8", true).as_deref(), Some("04:33 · 7:33 PM UTC-8"));
        assert_eq!(with_their_time(&line, "57=+1", false), None);
    }
}
