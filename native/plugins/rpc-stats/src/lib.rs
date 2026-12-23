//! RpcStats: Equicord's RPCStats for Phoenix. Adds an activity to your
//! profile that counts the messages you have sent today, or since the plugin
//! started counting: "Messages sent today: 12".
//!
//! Every message the account sends is counted, from any device, as Discord
//! tells Phoenix of it; what Discord writes in its name, such as that it
//! pinned a message, is not. The count for today starts again at local
//! midnight.
//! The original's Last.fm album and its image are left out: the first needs
//! a Last.fm API key, the second an application's image.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Host, PcStr, Plugin, Status, TaskHandle, TimerAction, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{local_date, presence};
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const TITLE: &str = "RpcStats";
/// Without that setting Discord hides every activity, this one too.
const DESCRIPTION: &str = "Counts the messages you send in an activity, while Activity Privacy shares it.";
const OPTIONS: &[Opt] = &[
    // The switch the page had for what the plugin's own does. It shows only
    // for someone who had it off, until they put it on.
    Opt::only("on", "off"),
    Opt::switch("on", "Show the activity", "", true),
    Opt::only("on", "on"),
    Opt::text("title", "Title", "", "RPCStats"),
    Opt::choice("all_time", "Count", "", &["Today", "All time"], "Today"),
];
const NAMESPACE: &str = "stats";
const RESET: &str = "reset";
/// How long a count waits to be saved, with those that follow it.
const SETTLE: Duration = Duration::from_secs(5);
/// How often the date is looked at.
const DATE: Duration = Duration::from_secs(300);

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

    /// These counts and `before`, which a reset took away.
    fn with(&self, before: &Self) -> Self {
        let today = if self.date == before.date { before.today } else { 0 };
        Self { date: self.date.clone(), today: self.today + today, all: self.all + before.all }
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

/// Whether a message is one the account wrote, a reply or not, and not
/// what Discord says in its name.
fn is_written(message: &str) -> bool {
    serde_json::from_str::<Value>(message).is_ok_and(|message| matches!(message["type"].as_u64().unwrap_or(0), 0 | 19))
}

/// The page's row for the counts, which starts them again, or takes that
/// back.
fn rows(stats: &Stats, undo: bool) -> Vec<Row> {
    vec![
        Row::Section { title: "Sent so far".into(), subtitle: String::new() },
        Row::Button {
            id: RESET.into(),
            title: format!("{} today, {} in all", stats.today, stats.all),
            subtitle: String::new(),
            label: if undo { "Undo".into() } else { "Reset".into() },
        },
    ]
}

struct Shared {
    host: Host,
    options: Options,
    stats: Mutex<Stats>,
    /// The counts before the last reset, until another message is sent.
    undo: Mutex<Option<Stats>>,
    /// Whether the counts wait to be saved.
    waiting: AtomicBool,
    /// Held while the counts are written: a second writer is refused.
    saving: Mutex<()>,
}

impl Shared {
    fn stats(&self) -> MutexGuard<'_, Stats> {
        self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn undo(&self) -> MutexGuard<'_, Option<Stats>> {
        self.undo.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn load(&self) {
        let Ok(read) = self.host.storage().and_then(|storage| storage.begin_read(NAMESPACE)) else { return };
        let number = |key: &[u8]| -> u64 {
            read.get(key).ok().flatten().and_then(|bytes| bytes.try_into().ok()).map_or(0, u64::from_le_bytes)
        };
        let date = read.get(b"date").ok().flatten().and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_default();
        let mut stats = Stats { date, today: number(b"today"), all: number(b"all") };
        stats.roll(&local_date());
        *self.stats() = stats;
    }

    /// Saves the counts and shows them on the page.
    fn save(&self) {
        let _one = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let stats = self.stats().clone();
        let _ = self.options.set_extra(rows(&stats, self.undo().is_some()));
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

    /// A message the account sent. The counts are saved a little later,
    /// once for all that are sent meanwhile.
    fn sent(self: &Arc<Self>) {
        self.stats().count(&local_date());
        self.refresh();
        if self.waiting.swap(true, Ordering::AcqRel) {
            return;
        }
        let shared = Arc::clone(self);
        let saves = self.host.tasks().and_then(|tasks| {
            tasks.after(SETTLE, move || {
                shared.waiting.store(false, Ordering::Release);
                // Until the page says Reset again, a click still takes the
                // last one back.
                *shared.undo() = None;
                shared.save();
            })
        });
        match saves {
            Ok(saves) => saves.detach(),
            Err(_) => self.waiting.store(false, Ordering::Release),
        }
    }

    /// Past midnight, today's count starts again.
    fn tick(&self) {
        let counted = {
            let mut stats = self.stats();
            let counted = stats.today > 0;
            stats.roll(&local_date()) && counted
        };
        if counted {
            self.save();
            self.refresh();
        }
    }

    /// Starts both counts again, or takes that back.
    fn reset(&self) {
        {
            let (mut stats, mut undo) = (self.stats(), self.undo());
            *stats = match undo.take() {
                Some(before) => stats.with(&before),
                None => {
                    *undo = Some(stats.clone());
                    Stats { date: stats.date.clone(), ..Stats::default() }
                }
            };
        }
        self.save();
        self.refresh();
    }

    fn added(&self) -> Option<Value> {
        if !self.options.on("on") {
            return None;
        }
        // Shown as of today even before the timer has rolled the count.
        let mut stats = self.stats().clone();
        stats.roll(&local_date());
        let line = stats.line(self.options.text("all_time") == "All time");
        Some(activity(&self.options.text("title"), line))
    }
}

struct RpcStats {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for RpcStats {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            stats: Mutex::default(),
            undo: Mutex::default(),
            waiting: AtomicBool::new(false),
            saving: Mutex::new(()),
        };
        shared.load();
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.options.set_extra(rows(&shared.stats().clone(), false))?;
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
            if event.account != 0 && event.user == event.account && is_written(event.json) {
                events.sent();
            }
        })?;
        let ticker = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(DATE, DATE, move || {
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
        match unsafe { id.as_str() } {
            Ok(RESET) => shared.reset(),
            Ok(id) if shared.options.handle(id, value).unwrap_or(false) => shared.refresh(),
            _ => {}
        }
    });
}

export_plugin! {
    type: RpcStats,
    id: "protonncord.rpc-stats",
    name: "RpcStats",
    version: "0.1.0",
    capabilities: ["presence", "events", "settings", "storage", "tasks"]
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
    fn a_reset_can_be_taken_back() {
        let before = Stats { date: "2026-12-05".into(), today: 3, all: 10 };
        let mut after = Stats { date: before.date.clone(), ..Stats::default() };
        assert_eq!(after.with(&before), before);
        after.count("2026-12-06");
        assert_eq!(after.with(&before), Stats { date: "2026-12-06".into(), today: 1, all: 11 });
    }

    #[test]
    fn only_what_the_account_wrote_counts() {
        assert!(is_written(r#"{"content":"hi"}"#));
        assert!(is_written(r#"{"type":19}"#));
        assert!(!is_written(r#"{"type":6}"#), "a pinned message");
        assert!(!is_written(r#"{"type":3}"#), "a call");
    }

    #[test]
    fn the_manifests_page_is_the_first_one_shown() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = &manifest["settings"]["items"];
        assert_eq!((&items[0]["id"], &items[1]["id"]), (&json!("title"), &json!("all_time")));
        let Row::Button { title, label, .. } = &rows(&Stats::default(), false)[1] else { panic!("not a button") };
        assert_eq!((&items[3]["title"], &items[3]["label"]), (&json!(title), &json!(label)));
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
