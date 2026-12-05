//! ShowTimeoutDuration: Vencord's plugin of the same name for Phoenix. A
//! timed-out member's row in the member list shows how long their timeout
//! has left, counting down.
//!
//! Vencord also puts it on the timeout icon of their messages; Phoenix
//! tells plugins of timeouts only in the member list.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, SettingsItem, Status, TaskHandle, TimerAction, export_plugin};
use protonncord_plugin_kit::{header::Decoration, member_list};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "ShowTimeoutDuration";
const DESCRIPTION: &str = "Shows how long a timeout has left in the member list.";
/// How often a shown countdown is brought up to date.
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

/// The tag for a member whose timeout ends at `until`, at `now`.
fn tag(until: &str, now: i64) -> Option<String> {
    Some(format!("⏳ {}", left(member_list::iso_millis(until)? - now)?))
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
        settings.set_items(&[SettingsItem::Text { title: "Member list", subtitle: "The time left goes after a timed-out member's name" }])?;
        // Some countdown was drawn since the last tick.
        let shown = Arc::new(AtomicBool::new(false));
        let drawn = Arc::clone(&shown);
        let host = self.host;
        let logged = Mutex::new(false);
        let members = self.host.member_list()?;
        members.set(move |row| {
            let member = member_list::listed(row.json)?;
            let tag = tag(member.timeout_until.as_deref()?, now())?;
            drawn.store(true, Ordering::Release);
            let mut logged = logged.lock().unwrap_or_else(PoisonError::into_inner);
            if !*logged {
                *logged = true;
                host.log(LogLevel::INFO, &format!("showed a timeout \"{tag}\""));
            }
            Decoration::tag(tag).answer()
        })?;
        self.timer = Some(self.host.tasks()?.every(TICK, TICK, move || {
            if shown.swap(false, Ordering::AcqRel) {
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
    fn a_timeout_is_counted_from_now() {
        let now = member_list::iso_millis("2030-01-01T00:00:00+00:00").unwrap();
        assert_eq!(tag("2030-01-01T01:30:00.000000+00:00", now).as_deref(), Some("⏳ 1h 30m"));
        assert_eq!(tag("2029-12-31T23:00:00+00:00", now), None);
        assert_eq!(tag("never", now), None);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["subtitle"], "The time left goes after a timed-out member's name");
        assert_eq!(manifest["capabilities"], serde_json::json!(["member_list", "settings", "tasks"]));
    }
}
