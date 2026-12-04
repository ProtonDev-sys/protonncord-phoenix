//! SendTimestamps: Vencord's plugin of the same name for Phoenix. A time
//! written in backticks, such as `` `18:30` `` or `` `6:30 pm` ``, is sent
//! as a Discord timestamp for the next time the clock shows it where the
//! user is, so everyone reads it in their own time zone.

use protoncord_phoenix_api::{Host, Plugin, Settings, SettingsItem, Status, export_plugin};
use protonncord_plugin_kit::edit_content;
use regex::{Captures, Regex};
use std::sync::LazyLock;

static TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)`(\d{1,2}):(\d{2}) ?([ap]m)?`").expect("the time pattern is valid"));

/// The hour (0 to 23) and minute a written time stands for, if it is one.
fn clock(hour: &str, minute: &str, half: Option<&str>) -> Option<(u16, u16)> {
    let (hour, minute): (u16, u16) = (hour.parse().ok()?, minute.parse().ok()?);
    if minute > 59 {
        return None;
    }
    let hour = match half.map(str::to_ascii_lowercase).as_deref() {
        None if hour < 24 => hour,
        Some("am") if (1..=12).contains(&hour) => hour % 12,
        Some("pm") if (1..=12).contains(&hour) => hour % 12 + 12,
        _ => return None,
    };
    Some((hour, minute))
}

/// `text` with each time in backticks made a timestamp; `next` gives the
/// Unix time of the next time the clock shows an hour and minute.
fn stamped(text: &str, next: impl Fn(u16, u16) -> Option<i64>) -> String {
    TIME.replace_all(text, |found: &Captures| {
        clock(&found[1], &found[2], found.get(3).map(|half| half.as_str()))
            .and_then(|(hour, minute)| next(hour, minute))
            .map_or_else(|| found[0].to_owned(), |unix| format!("<t:{unix}:t>"))
    })
    .into_owned()
}

/// Seconds between 1601, where Windows counts from, and 1970.
const UNIX_FROM_WINDOWS: i64 = 11_644_473_600;
const TICKS: i64 = 10_000_000;

/// The Unix time of the next time the local clock shows `hour:minute`.
fn next_local(hour: u16, minute: u16) -> Option<i64> {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::{
            SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime},
            Time::{FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime},
        },
    };
    fn ticks(time: &SYSTEMTIME) -> Option<i64> {
        let mut file = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        // SAFETY: both point to live values.
        (unsafe { SystemTimeToFileTime(time, &mut file) } != 0)
            .then(|| (i64::from(file.dwHighDateTime) << 32) | i64::from(file.dwLowDateTime))
    }
    fn system(ticks: i64) -> Option<SYSTEMTIME> {
        let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        // SAFETY: SYSTEMTIME is plain data and both point to live values.
        let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
        (unsafe { FileTimeToSystemTime(&file, &mut time) } != 0).then_some(time)
    }
    fn utc(local: &SYSTEMTIME) -> Option<i64> {
        // SAFETY: SYSTEMTIME is plain data and every pointer is live; a null
        // zone is the user's own.
        let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
        if unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), local, &mut utc) } == 0 {
            return None;
        }
        Some(ticks(&utc)? / TICKS - UNIX_FROM_WINDOWS)
    }
    // SAFETY: SYSTEMTIME and FILETIME are plain data written by the calls.
    let (mut local, now) = unsafe {
        let mut local: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut local);
        let mut now = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        GetSystemTimeAsFileTime(&mut now);
        (local, ((i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime)) / TICKS - UNIX_FROM_WINDOWS)
    };
    (local.wHour, local.wMinute, local.wSecond, local.wMilliseconds) = (hour, minute, 0, 0);
    let today = utc(&local)?;
    if today > now {
        return Some(today);
    }
    let tomorrow = system(ticks(&local)? + 86_400 * TICKS)?;
    utc(&tomorrow)
}

struct SendTimestamps {
    host: Host,
    settings: Settings,
}

impl Plugin for SendTimestamps {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, settings: host.settings()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.settings.publish_page(
            "SendTimestamps",
            "Turns a time you write in backticks into a timestamp everyone sees in their own time zone.",
        )?;
        self.settings.set_items(&[
            SettingsItem::Section { title: "Writing a time", subtitle: "" },
            SettingsItem::Text {
                title: "`18:30` or `6:30 pm`",
                subtitle: "Becomes the next time it is 18:30 where you are",
            },
        ])?;
        self.host.send_hooks()?.set(|outgoing| {
            if outgoing.message != 0 {
                return None;
            }
            edit_content(outgoing.body, |content| Some(stamped(content, next_local)))
        })
    }
}

export_plugin! {
    type: SendTimestamps,
    id: "protonncord.send-timestamps",
    name: "SendTimestamps",
    version: "0.1.0",
    capabilities: ["send", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_in_backticks_become_timestamps() {
        let next = |hour: u16, minute: u16| Some(i64::from(hour) * 100 + i64::from(minute));
        assert_eq!(stamped("at `18:30` ok", next), "at <t:1830:t> ok");
        assert_eq!(stamped("`6:05 pm` and `6:05AM`", next), "<t:1805:t> and <t:605:t>");
        assert_eq!(stamped("`12:00 am` `12:00 pm`", next), "<t:0:t> <t:1200:t>");
        assert_eq!(stamped("`25:00` `13:00 pm` `9:60` 18:30", next), "`25:00` `13:00 pm` `9:60` 18:30");
    }

    #[test]
    fn the_next_time_is_within_a_day() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        for (hour, minute) in [(0, 0), (12, 30), (23, 59)] {
            let next = next_local(hour, minute).unwrap();
            assert!(next > now && next <= now + 86_400 + 3_600, "{hour}:{minute} -> {next}, now {now}");
        }
    }
}
