//! VoiceChannelLog: Equicord's plugin of the same name for Phoenix. Logs
//! who joins, leaves and moves between voice channels, the newest changes
//! first. Equicord shows a channel's log from its menu; here the settings
//! page lists them, of every server or of those picked.
//!
//! The log is kept while Phoenix runs. The host knows where someone was
//! only once it has seen them in voice, so a leave is placed only then.

use protoncord_phoenix_api::{
    EVENT_VOICE_STATE, Event, Host, LogLevel, NAMED_USER, PcStr, Plugin, SERVERS, Status, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    Named, local_time,
    soon::Soon,
    voice::{Change, Place, change},
};
use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const OPTIONS: &[Opt] = &[
    Opt::list("servers", "Only in", SERVERS, ""),
    Opt::switch("own", "Your own changes", "", true),
];

/// The most changes kept, all of them on the page.
const KEPT: usize = 100;
/// How long after a change the page is drawn again, with those that came
/// after it.
const DELAY: Duration = Duration::from_secs(2);

/// One logged change: what happened, and when.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    what: String,
    time: String,
}

/// A change in words, of `user`, with where they were and are.
fn said(user: &str, change: Change, place: impl Fn(u64) -> Place) -> String {
    match change {
        Change::Joined(now) => format!("{user} joined {}", place(now)),
        Change::Left(before) => format!("{user} left {}", place(before)),
        Change::Moved(before, now) => {
            let (before, now) = (place(before), place(now));
            let server = now.in_the_server();
            match (before.channel, now.channel) {
                (Some(before), Some(now)) => format!("{user} moved from {before} to {now}{server}"),
                (None, Some(now)) => format!("{user} moved to {now}{server}"),
                (_, None) => format!("{user} moved to another voice channel{server}"),
            }
        }
    }
}

/// Adds a change, and drops the oldest past the most kept.
fn add(log: &mut VecDeque<Entry>, entry: Entry) {
    log.push_back(entry);
    while log.len() > KEPT {
        log.pop_front();
    }
}

struct Shared {
    host: Host,
    options: Options,
    /// Newest last.
    log: Mutex<VecDeque<Entry>>,
    drawing: Soon,
    /// Logged once, when the first voice change arrives.
    seen: AtomicBool,
}

impl Shared {
    fn event(self: &Arc<Self>, event: &Event<'_>) {
        if !self.seen.swap(true, Ordering::AcqRel) {
            self.host.log(LogLevel::INFO, "logging voice changes");
        }
        let Some(change) = change(event) else { return };
        if event.user == event.account && !self.options.on("own") {
            return;
        }
        let servers = self.options.ids("servers");
        if !servers.is_empty() && !servers.contains(&event.guild) {
            return;
        }
        let Ok(events) = self.host.events() else { return };
        let user = events.lookup(NAMED_USER, event.user).ok().and_then(|json| Named::parse(&json)).map(|user| user.name);
        let user = user.filter(|name| !name.is_empty()).or_else(|| (!event.text.is_empty()).then(|| event.text.to_owned()));
        let user = user.unwrap_or_else(|| format!("User {}", event.user));
        let what = said(&user, change, |channel| Place::of(events, channel, event.guild));
        add(&mut self.log.lock().unwrap_or_else(PoisonError::into_inner), Entry { what, time: local_time() });
        let shared = Arc::clone(self);
        self.drawing.ask(move || shared.show());
    }

    fn show(&self) {
        let mut rows = vec![Row::Section { title: "Recent".into(), subtitle: String::new() }];
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        if log.is_empty() {
            rows.push(Row::Text { title: "No voice changes yet".into(), subtitle: String::new() });
        }
        rows.extend(log.iter().rev().map(|entry| Row::Text { title: entry.what.clone(), subtitle: entry.time.clone() }));
        drop(log);
        let _ = self.options.set_extra(rows);
    }
}

struct VoiceChannelLog {
    shared: Arc<Shared>,
}

impl Plugin for VoiceChannelLog {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            log: Mutex::default(),
            drawing: Soon::new(host, DELAY),
            seen: AtomicBool::new(false),
        };
        Ok(Self { shared: Arc::new(shared) })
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
        shared.host.events()?.subscribe(event_bit(EVENT_VOICE_STATE), move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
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
    fn a_change_is_one_line() {
        let place = |channel: u64| Place {
            channel: match channel {
                11 => Some("General".to_owned()),
                12 => Some("Music".to_owned()),
                _ => None,
            },
            server: Some("Tea Room".to_owned()),
            in_server: true,
        };
        assert_eq!(said("Ann", Change::Joined(11), place), "Ann joined General in Tea Room");
        assert_eq!(said("Ann", Change::Left(13), place), "Ann left a voice channel in Tea Room");
        assert_eq!(said("Ann", Change::Moved(11, 12), place), "Ann moved from General to Music in Tea Room");
        assert_eq!(said("Ann", Change::Moved(13, 12), place), "Ann moved to Music in Tea Room");
        assert_eq!(said("Ann", Change::Moved(11, 13), place), "Ann moved to another voice channel in Tea Room");
    }

    #[test]
    fn the_log_keeps_the_newest() {
        let mut log = VecDeque::new();
        for number in 0..KEPT + 5 {
            add(&mut log, Entry { what: number.to_string(), time: String::new() });
        }
        assert_eq!((log.len(), log[0].what.as_str()), (KEPT, "5"));
    }
}
