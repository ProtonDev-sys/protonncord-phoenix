//! RpcStats: Equicord's RPCStats for Phoenix. Adds an activity to your
//! profile that counts the messages you have sent today, or since the plugin
//! started counting: "Messages sent today: 12".
//!
//! Every message the account sends is counted, from any device, as Discord
//! tells Phoenix of it. The count for today starts again at local midnight.
//! The original's Last.fm album and its image are left out: the first needs
//! a Last.fm API key, the second an application's image.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Host, PcStr, Plugin, Status, TaskHandle, TimerAction, event_bit, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{local_date, presence};
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const OPTIONS: &[Opt] = &[
    Opt::section("Stats", ""),
    Opt::switch("on", "Show the activity", "Others see it while Activity Privacy shares your activity", true),
    Opt::text("title", "Title", "The activity's name", "RPCStats"),
    Opt::switch("all_time", "All time", "Count every message sent since the plugin started, not only today's", false),
];
const NAMESPACE: &str = "stats";

/// The counts, as kept in storage.
#[derive(Clone, Debug, Default, PartialEq)]
struct Stats {
    /// The local date `today` counts.
    date: String,
    today: u64,
    all: u64,
}

impl Stats {
    /// Starts today's count again when the date is another; whether it did.
    fn roll(&mut self, date: &str) -> bool {
        if self.date == date {
            return false;
        }
        self.date = date.to_owned();
        self.today = 0;
        true
    }

    fn count(&mut self, date: &str) {
        self.roll(date);
        self.today += 1;
        self.all += 1;
    }

    /// The activity's line, as the original writes it.
    fn line(&self, all_time: bool) -> String {
        if all_time {
            format!("Messages sent all time: {}", self.all)
        } else {
            format!("Messages sent today: {}", self.today)
        }
    }
}

/// The activity: the title as its name, the count as its details.
fn activity(title: &str, line: String) -> Value {
    let title = title.trim();
    let name: String = if title.is_empty() { "RPCStats".into() } else { title.chars().take(128).collect() };
    json!({ "name": name, "type": presence::PLAYING, "details": line })
}

struct Shared {
    host: Host,
    options: Options,
    stats: Mutex<Stats>,
}

impl Shared {
    fn load(&self) {
        let Ok(read) = self.host.storage().and_then(|storage| storage.begin_read(NAMESPACE)) else { return };
        let number = |key: &[u8]| -> u64 {
            read.get(key).ok().flatten().and_then(|bytes| bytes.try_into().ok()).map_or(0, u64::from_le_bytes)
        };
        let date = read.get(b"date").ok().flatten().and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default();
        *self.stats.lock().unwrap_or_else(PoisonError::into_inner) =
            Stats { date, today: number(b"today"), all: number(b"all") };
    }

    fn save(&self, stats: &Stats) {
        let Ok(mut write) = self.host.storage().and_then(|storage| storage.begin_write(NAMESPACE)) else { return };
        let _ = write
            .put(b"date", stats.date.as_bytes())
            .and_then(|()| write.put(b"today", stats.today.to_le_bytes()))
            .and_then(|()| write.put(b"all", stats.all.to_le_bytes()))
            .and_then(|()| write.commit());
    }

    fn refresh(&self) {
        if let Ok(presence) = self.host.presence() {
            let _ = presence.refresh();
        }
    }

    /// A message the account sent.
    fn sent(&self) {
        let stats = {
            let mut stats = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
            stats.count(&local_date());
            stats.clone()
        };
        self.save(&stats);
        self.refresh();
    }

    /// Past midnight, today's count starts again.
    fn tick(&self) {
        let stats = {
            let mut stats = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
            if !stats.roll(&local_date()) {
                return;
            }
            stats.clone()
        };
        self.save(&stats);
        self.refresh();
    }

    fn added(&self) -> Option<Value> {
        if !self.options.on("on") {
            return None;
        }
        // Shown as of today even before the timer has rolled the count.
        let mut stats = self.stats.lock().unwrap_or_else(PoisonError::into_inner).clone();
        stats.roll(&local_date());
        let line = stats.line(self.options.on("all_time"));
        Some(activity(&self.options.text("title"), line))
    }
}

struct RpcStats {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for RpcStats {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, stats: Mutex::default() };
        shared.load();
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("RpcStats", "Adds an activity to your profile counting the messages you send.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let hook = Arc::clone(shared);
        shared.host.presence()?.set(move |sent| {
            let added = hook.added()?;
            presence::edit(sent.json, |activities| {
                activities.push(added);
                true
            })
        })?;
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| {
            if event.account != 0 && event.user == event.account {
                events.sent();
            }
        })?;
        let ticker = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(60), Duration::from_secs(60), move || {
            ticker.tick();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value).unwrap_or(false)
        {
            shared.refresh();
        }
    });
}

export_plugin! {
    type: RpcStats,
    id: "protonncord.rpc-stats",
    name: "RpcStats",
    version: "0.1.0",
    capabilities: ["presence", "events", "settings", "storage", "tasks", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_today_and_all_time() {
        let mut stats = Stats::default();
        stats.count("2026-12-05");
        stats.count("2026-12-05");
        assert_eq!(stats.line(false), "Messages sent today: 2");
        stats.count("2026-12-06");
        assert_eq!(stats.line(false), "Messages sent today: 1");
        assert_eq!(stats.line(true), "Messages sent all time: 3");
        assert!(!stats.roll("2026-12-06"));
        assert!(stats.roll("2026-12-07"));
        assert_eq!((stats.today, stats.all), (0, 3));
    }

    #[test]
    fn the_activity_is_the_title_and_the_count() {
        assert_eq!(
            activity(" Stats ", "Messages sent today: 1".into()),
            json!({"name": "Stats", "type": 0, "details": "Messages sent today: 1"})
        );
        assert_eq!(activity("", String::new())["name"], "RPCStats");
    }
}
