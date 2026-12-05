//! Ghosted: Equicord's plugin of the same name for Phoenix. Counts the DMs
//! whose last message is from the other person, so you can see who is
//! still waiting for an answer. Equicord shows the count beside the DM
//! list; Phoenix's list cannot be drawn on, so the plugin's page lists
//! them, each with a button to clear it.
//!
//! The plugin learns from the messages it sees while Discord is open. An
//! answer sent from another device while Discord was closed is not seen;
//! clear that DM with its button.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Host, LogLevel, NAMED_CHANNEL, PcStr, Plugin, Status, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{Named, ids, local_time, snowflake, user_name};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Count", ""),
    Opt::switch("groups", "Group DMs", "", false),
    Opt::switch("bots", "DMs from bots", "", false),
    Opt::section("Never count", ""),
    Opt::text("exempt", "These users", "User IDs, separated by commas", ""),
];

const NAMESPACE: &str = "waiting";
/// A row's button that clears its DM: `done.<channel ID>`.
const DONE: &str = "done.";
/// Discord's message types a person writes: a message and a reply.
const WRITTEN: [u64; 2] = [0, 19];

/// A DM waiting for your answer.
#[derive(Clone, Debug, Default, PartialEq)]
struct Waiting {
    /// Who wrote last.
    name: String,
    /// A group's name, or empty for a DM.
    group: String,
    /// When they wrote, as the local clock showed it.
    since: String,
}

impl Waiting {
    fn to_json(&self) -> String {
        json!({"name": self.name, "group": self.group, "since": self.since}).to_string()
    }

    fn from_json(bytes: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let text = |field: &str| value[field].as_str().unwrap_or_default().to_owned();
        Some(Self { name: text("name"), group: text("group"), since: text("since") })
    }

    fn row(&self, channel: u64) -> Row {
        let place = if self.group.is_empty() { String::new() } else { format!("In {} · ", self.group) };
        Row::Button {
            id: format!("{DONE}{channel}"),
            title: self.name.clone(),
            subtitle: format!("{place}Since {}", self.since),
            label: "Done".into(),
        }
    }
}

/// What one DM message does to the count.
#[derive(Debug, PartialEq)]
enum Change {
    /// You wrote: the DM is answered.
    Answered,
    /// They wrote: the DM waits for you.
    Waits,
    /// Not counted.
    Nothing,
}

/// How a message in a DM changes the count. `group` is whether it is a
/// group DM.
fn change(message: &Value, account: u64, group: bool, options: (bool, bool, &str)) -> Change {
    let (groups, bots, exempt) = options;
    let author = snowflake(&message["author"]["id"]);
    if author == 0 || !WRITTEN.contains(&message["type"].as_u64().unwrap_or(0)) {
        return Change::Nothing;
    }
    if author == account {
        return Change::Answered;
    }
    let bot = message["author"]["bot"].as_bool() == Some(true);
    if (group && !groups) || (bot && !bots) || ids(exempt).contains(&author) {
        return Change::Nothing;
    }
    Change::Waits
}

fn count(waiting: usize) -> String {
    match waiting {
        0 => "No DM is waiting for you".to_owned(),
        1 => "1 DM is waiting for you".to_owned(),
        count => format!("{count} DMs are waiting for you"),
    }
}

struct Shared {
    host: Host,
    options: Options,
    /// DMs waiting for an answer, by channel.
    waiting: Mutex<BTreeMap<u64, Waiting>>,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        if event.guild != 0 {
            return;
        }
        let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        let channel = self
            .host
            .events()
            .ok()
            .and_then(|events| events.lookup(NAMED_CHANNEL, event.channel).ok())
            .and_then(|json| Named::parse(&json));
        let group = channel.as_ref().is_some_and(|channel| channel.kind == 3);
        let options = (self.options.on("groups"), self.options.on("bots"), self.options.text("exempt"));
        match change(&message, event.account, group, (options.0, options.1, &options.2)) {
            Change::Answered => {
                let cleared = self.clear(event.channel);
                let left = self.waiting.lock().unwrap_or_else(PoisonError::into_inner).len();
                let what = if cleared { "you answered a DM" } else { "you wrote in a DM" };
                self.host.log(LogLevel::INFO, &format!("{what}; {left} waiting"));
            }
            Change::Waits => {
                let waiting = Waiting {
                    name: user_name(&message["author"]).unwrap_or("Someone").to_owned(),
                    group: channel.filter(|_| group).map(|channel| channel.shown("Group")).unwrap_or_default(),
                    since: local_time(),
                };
                self.save(event.channel, Some(&waiting));
                self.waiting.lock().unwrap_or_else(PoisonError::into_inner).insert(event.channel, waiting);
                self.show();
            }
            Change::Nothing => {}
        }
    }

    /// Takes a DM off the list. Returns whether it was there.
    fn clear(&self, channel: u64) -> bool {
        let removed = self.waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&channel).is_some();
        if removed {
            self.save(channel, None);
            self.show();
        }
        removed
    }

    fn save(&self, channel: u64, waiting: Option<&Waiting>) {
        let saved = (|| {
            let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
            match waiting {
                Some(waiting) => write.put(channel.to_string(), waiting.to_json())?,
                None => write.delete(channel.to_string())?,
            }
            write.commit()
        })();
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not save the DMs waiting: status {status}"));
        }
    }

    fn load(&self) -> Result<(), Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let mut waiting = BTreeMap::new();
        for key in read.list_prefix("")? {
            let Some(channel) = std::str::from_utf8(&key).ok().and_then(|id| id.parse::<u64>().ok()) else { continue };
            if let Some(item) = read.get(&key)?.and_then(|bytes| Waiting::from_json(&bytes)) {
                waiting.insert(channel, item);
            }
        }
        read.abort()?;
        *self.waiting.lock().unwrap_or_else(PoisonError::into_inner) = waiting;
        Ok(())
    }

    fn show(&self) {
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows = vec![
            Row::Section { title: "Unanswered".into(), subtitle: String::new() },
            Row::Text { title: count(waiting.len()), subtitle: String::new() },
        ];
        rows.extend(waiting.iter().map(|(&channel, item)| item.row(channel)));
        drop(waiting);
        let _ = self.options.set_extra(rows);
    }
}

struct Ghosted {
    shared: Arc<Shared>,
}

impl Plugin for Ghosted {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, waiting: Mutex::new(BTreeMap::new()) };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load()?;
        shared.options.publish("Ghosted", "Counts the DMs you have left unanswered.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| events.event(event))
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
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        match id.strip_prefix(DONE).and_then(|channel| channel.parse::<u64>().ok()) {
            Some(channel) => {
                shared.clear(channel);
            }
            None => {
                let _ = shared.options.handle(id, value);
            }
        }
    });
}

export_plugin! {
    type: Ghosted,
    id: "protonncord.ghosted",
    name: "Ghosted",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(author: &str, kind: u64, bot: bool) -> Value {
        json!({"type": kind, "author": {"id": author, "username": "ann", "bot": bot}})
    }

    #[test]
    fn your_message_answers_and_theirs_waits() {
        let all = (true, true, "");
        assert_eq!(change(&message("1", 0, false), 1, false, all), Change::Answered);
        assert_eq!(change(&message("40", 0, false), 1, false, all), Change::Waits);
        assert_eq!(change(&message("40", 19, false), 1, true, all), Change::Waits);
        // A call or a pin notice is not written by them.
        assert_eq!(change(&message("40", 3, false), 1, false, all), Change::Nothing);
        assert_eq!(change(&json!({"type": 0}), 1, false, all), Change::Nothing);
    }

    #[test]
    fn the_options_leave_dms_out() {
        let none = (false, false, "41");
        assert_eq!(change(&message("40", 0, false), 1, true, none), Change::Nothing);
        assert_eq!(change(&message("40", 0, true), 1, false, none), Change::Nothing);
        assert_eq!(change(&message("41", 0, false), 1, false, none), Change::Nothing);
        assert_eq!(change(&message("40", 0, false), 1, false, none), Change::Waits);
        // Your own message in a group answers it even when groups are not counted.
        assert_eq!(change(&message("1", 0, false), 1, true, none), Change::Answered);
    }

    #[test]
    fn a_waiting_dm_round_trips_and_reads_as_a_row() {
        let item = Waiting { name: "Ann".into(), group: "Tea".into(), since: "12:00, 5 Dec".into() };
        assert_eq!(Waiting::from_json(item.to_json().as_bytes()), Some(item.clone()));
        let Row::Button { id, title, subtitle, label } = item.row(20) else { panic!("not a button") };
        assert_eq!((id.as_str(), title.as_str(), subtitle.as_str(), label.as_str()), ("done.20", "Ann", "In Tea · Since 12:00, 5 Dec", "Done"));
        assert_eq!(count(0), "No DM is waiting for you");
        assert_eq!(count(2), "2 DMs are waiting for you");
    }
}
