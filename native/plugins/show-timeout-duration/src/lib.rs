//! ShowTimeoutDuration: Vencord's plugin of the same name for Phoenix. A
//! timed-out member's row in the member list shows how long their timeout
//! has left, counting down.
//!
//! Vencord also puts it on the timeout icon of their messages; Phoenix
//! tells plugins of timeouts only in the member list.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, Status, TaskHandle, TimerAction, export_plugin};
use protonncord_plugin_kit::{header::Decoration, member_list};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "ShowTimeoutDuration";
const DESCRIPTION: &str = "Shows how long a timeout has left in the member list.";
/// How often to look whether a countdown is due to change.
const TICK: Duration = Duration::from_secs(30);

/// `millis` as the time left: `2d 3h`, `1h 5m`, `12m` or `<1m`.
fn left(millis: i64) -> Option<String> {
    if millis <= 0 {
        return None;
    }
    let minutes = millis / 60_000;
    let (days, hours, minutes) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    Some(match (days, hours, minutes) {
        (0, 0, 0) => "<1m".to_owned(),
        (0, 0, minutes) => format!("{minutes}m"),
        (0, hours, minutes) => format!("{hours}h {minutes}m"),
        (days, hours, _) => format!("{days}d {hours}h"),
    })
}

/// How long until what [`left`] wrote for `millis` is another: until the
/// minute is over, or the hour where only those are shown.
fn stands(millis: i64) -> i64 {
    let shown = if millis >= 1440 * 60_000 { 3_600_000 } else { 60_000 };
    millis % shown + 1
}

/// Whether the row in `json` tells of no timeout, as nearly all do.
fn none_told(json: &str) -> bool {
    !json.contains(r#""communication_disabled_until""#) || json.contains(r#""communication_disabled_until":null"#)
}

/// The tag for a member whose timeout ends at `until`, at `now`.
/// And when it is to be written again.
fn tag(until: &str, now: i64) -> Option<(String, i64)> {
    let millis = member_list::iso_millis(until)? - now;
    Some((format!("⏳ {}", left(millis)?), now + stands(millis)))
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

struct ShowTimeoutDuration {
    host: Host,
    timer: Option<TaskHandle>,
}

impl Plugin for ShowTimeoutDuration {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        // When the first of the countdowns drawn is to be drawn again.
        let due = Arc::new(AtomicI64::new(i64::MAX));
        let drawn = Arc::clone(&due);
        let host = self.host;
        let logged = Mutex::new(false);
        let members = self.host.member_list()?;
        members.set(move |row| {
            if none_told(row.json) {
                return None;
            }
            let member = member_list::listed(row.json)?;
            let (tag, until) = tag(member.timeout_until.as_deref()?, now())?;
            drawn.fetch_min(until, Ordering::AcqRel);
            let mut logged = logged.lock().unwrap_or_else(PoisonError::into_inner);
            if !*logged {
                *logged = true;
                host.log(LogLevel::INFO, &format!("showed a timeout \"{tag}\""));
            }
            Decoration::tag(tag).answer()
        })?;
        self.timer = Some(self.host.tasks()?.every(TICK, TICK, move || {
            if due.load(Ordering::Acquire) <= now() {
                due.store(i64::MAX, Ordering::Release);
                let _ = members.refresh();
            }
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

export_plugin! {
    type: ShowTimeoutDuration,
    id: "protonncord.show-timeout-duration",
    name: "ShowTimeoutDuration",
    version: "0.1.0",
    capabilities: ["member_list", "settings", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_left_is_written_short() {
        assert_eq!(left(0), None);
        assert_eq!(left(59_000).as_deref(), Some("<1m"));
        assert_eq!(left(12 * 60_000 + 5).as_deref(), Some("12m"));
        assert_eq!(left(65 * 60_000).as_deref(), Some("1h 5m"));
        assert_eq!(left((51 * 60 + 7) * 60_000).as_deref(), Some("2d 3h"));
    }

    #[test]
    fn a_countdown_stands_until_it_would_read_another() {
        for millis in [60_000, 119_999, 12 * 60_000 + 5, 65 * 60_000, 1440 * 60_000, (51 * 60 + 7) * 60_000] {
            let stands = stands(millis);
            assert_eq!(left(millis), left(millis - stands + 1));
            assert_ne!(left(millis), left(millis - stands), "{millis}");
        }
        assert!(none_told(r#"{"id":"7","communication_disabled_until":null}"#) && none_told(r#"{"id":"7"}"#));
        assert!(!none_told(r#"{"communication_disabled_until":"2030-01-01T00:00:00+00:00"}"#));
    }

    #[test]
    fn a_timeout_is_counted_from_now() {
        let now = member_list::iso_millis("2030-01-01T00:00:00+00:00").unwrap();
        let (words, until) = tag("2030-01-01T01:30:00.000000+00:00", now).unwrap();
        assert_eq!((words.as_str(), until), ("⏳ 1h 30m", now + 1));
        assert_eq!(tag("2029-12-31T23:00:00+00:00", now), None);
        assert_eq!(tag("never", now), None);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["capabilities"], serde_json::json!(["member_list", "settings", "tasks"]));
    }
}
