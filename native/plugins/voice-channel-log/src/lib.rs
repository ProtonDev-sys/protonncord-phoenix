//! VoiceChannelLog: Equicord's plugin of the same name for Phoenix. Logs
//! who joins, leaves and moves between voice channels, keeping the latest
//! 1000 changes in each of the 100 most recently active channels. Equicord
//! shows a channel's log from its menu; Phoenix's channel menu cannot be
//! added to yet, so the settings page lists the newest changes.
//!
//! The log is kept while Phoenix runs. The host knows where someone was
//! only once it has seen them in voice, so a leave is placed only then.

use protoncord_phoenix_api::{
    EVENT_VOICE_STATE, Event, Events, Host, LogLevel, NAMED_CHANNEL, NAMED_GUILD, NAMED_USER, PcStr, Plugin, Status,
    TaskHandle, TimerAction, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{Named, local_time};
use std::{
    collections::{HashMap, VecDeque},
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const OPTIONS: &[Opt] = &[Opt::section("Log", ""), Opt::switch("own", "Your own changes", "", true)];

/// Changes kept for each channel.
const PER_CHANNEL: usize = 1000;
/// Channels kept, the most recently active first.
const CHANNELS: usize = 100;
/// Changes listed on the settings page.
const SHOWN: usize = 30;

/// What someone did in a channel.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Did {
    Joined,
    Left,
}

/// The changes one voice event makes: `(channel, what)` for each channel.
fn changes(channel: u64, previous: Option<&str>) -> Vec<(u64, Did)> {
    let before = previous.and_then(|previous| previous.parse::<u64>().ok()).unwrap_or(0);
    let mut changes = Vec::new();
    if before != 0 && before != channel {
        changes.push((before, Did::Left));
    }
    if channel != 0 && before != channel {
        changes.push((channel, Did::Joined));
    }
    changes
}

/// One logged change.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    time: String,
    user: String,
    did: Did,
    /// The channel's server, or 0.
    guild: u64,
}

/// The log: per channel, newest last, and the channels by activity.
#[derive(Default)]
struct Log {
    channels: HashMap<u64, VecDeque<Entry>>,
    /// Channel IDs, most recently active last.
    order: VecDeque<u64>,
    /// Every change, newest last, for the page: channel and entry.
    newest: VecDeque<(u64, Entry)>,
}

impl Log {
    fn add(&mut self, channel: u64, entry: Entry) {
        let entries = self.channels.entry(channel).or_default();
        entries.push_back(entry.clone());
        while entries.len() > PER_CHANNEL {
            entries.pop_front();
        }
        self.order.retain(|&id| id != channel);
        self.order.push_back(channel);
        while self.order.len() > CHANNELS {
            if let Some(oldest) = self.order.pop_front() {
                self.channels.remove(&oldest);
                self.newest.retain(|(id, _)| *id != oldest);
            }
        }
        self.newest.push_back((channel, entry));
        while self.newest.len() > SHOWN {
            self.newest.pop_front();
        }
    }
}

struct Shared {
    host: Host,
    options: Options,
    log: Mutex<Log>,
    /// Set when the page needs drawing again.
    changed: AtomicBool,
    /// Logged once, when the first voice change arrives.
    seen: AtomicBool,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        if !self.seen.swap(true, Ordering::AcqRel) {
            self.host.log(LogLevel::INFO, "logging voice changes");
        }
        if event.user == event.account && !self.options.on("own") {
            return;
        }
        let changes = changes(event.channel, event.previous);
        if changes.is_empty() {
            return;
        }
        let Ok(events) = self.host.events() else { return };
        let user = named(&events, NAMED_USER, event.user)
            .map(|user| user.shown("User"))
            .unwrap_or_else(|| if event.text.is_empty() { format!("User {}", event.user) } else { event.text.to_owned() });
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        for (channel, did) in changes {
            log.add(channel, Entry { time: local_time(), user: user.clone(), did, guild: event.guild });
        }
        drop(log);
        self.changed.store(true, Ordering::Release);
    }

    fn show(&self) {
        let Ok(events) = self.host.events() else { return };
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let newest: Vec<(u64, Entry)> = log.newest.iter().rev().cloned().collect();
        let channels = log.channels.len();
        drop(log);
        let mut rows = vec![Row::Section { title: "Recent".into(), subtitle: String::new() }];
        if newest.is_empty() {
            rows.push(Row::Text { title: "No voice changes yet".into(), subtitle: String::new() });
        } else {
            rows.push(Row::Text {
                title: format!("{channels} channel{} logged", if channels == 1 { "" } else { "s" }),
                subtitle: String::new(),
            });
        }
        for (channel, entry) in newest {
            let place = place(&events, channel, entry.guild);
            let did = match entry.did {
                Did::Joined => "joined",
                Did::Left => "left",
            };
            rows.push(Row::Text { title: format!("{} {did} {place}", entry.user), subtitle: entry.time });
        }
        let _ = self.options.set_extra(rows);
    }
}

fn named(events: &Events, kind: u32, id: u64) -> Option<Named> {
    (id != 0).then(|| events.lookup(kind, id).ok().and_then(|json| Named::parse(&json))).flatten()
}

/// "General in Tea Room", or what is known of the channel and its server.
fn place(events: &Events, channel: u64, guild: u64) -> String {
    let found = named(events, NAMED_CHANNEL, channel);
    let guild = named(events, NAMED_GUILD, found.as_ref().map_or(guild, |found| if found.guild == 0 { guild } else { found.guild }));
    match (found, guild) {
        (Some(found), Some(guild)) if !found.name.is_empty() => format!("{} in {}", found.name, guild.name),
        (Some(found), None) if !found.name.is_empty() => found.name,
        (_, Some(guild)) => format!("a voice channel in {}", guild.name),
        (Some(found), None) if found.guild == 0 => "a call".to_owned(),
        _ => "a voice channel".to_owned(),
    }
}

struct VoiceChannelLog {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for VoiceChannelLog {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            log: Mutex::new(Log::default()),
            changed: AtomicBool::new(false),
            seen: AtomicBool::new(false),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("VoiceChannelLog", "Logs who joins and leaves voice channels.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_VOICE_STATE), move |event| events.event(event))?;
        // The page is drawn again at most every two seconds.
        let drawing = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(2), Duration::from_secs(2), move || {
            if drawing.changed.swap(false, Ordering::AcqRel) {
                drawing.show();
            }
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        self.timer = None;
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: VoiceChannelLog,
    id: "protonncord.voice-channel-log",
    name: "VoiceChannelLog",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_voice_change_is_logged_in_each_channel_it_touches() {
        assert_eq!(changes(11, Some("0")), [(11, Did::Joined)]);
        assert_eq!(changes(11, None), [(11, Did::Joined)]);
        assert_eq!(changes(12, Some("11")), [(11, Did::Left), (12, Did::Joined)]);
        assert_eq!(changes(0, Some("11")), [(11, Did::Left)]);
        assert!(changes(0, None).is_empty());
        // A mute or deafen keeps the channel.
        assert!(changes(11, Some("11")).is_empty());
    }

    #[test]
    fn the_log_keeps_the_latest_in_the_most_active_channels() {
        let entry = |user: &str| Entry { time: "12:00, 5 Dec".into(), user: user.into(), did: Did::Joined, guild: 0 };
        let mut log = Log::default();
        for _ in 0..PER_CHANNEL + 5 {
            log.add(1, entry("Ann"));
        }
        assert_eq!(log.channels[&1].len(), PER_CHANNEL);
        for channel in 2..=CHANNELS as u64 + 1 {
            log.add(channel, entry("Bo"));
        }
        // Channel 1 was the least recently active.
        assert!(!log.channels.contains_key(&1));
        assert_eq!(log.channels.len(), CHANNELS);
        assert_eq!(log.newest.len(), SHOWN);
        assert!(log.newest.iter().all(|(channel, _)| *channel != 1));
    }
}
