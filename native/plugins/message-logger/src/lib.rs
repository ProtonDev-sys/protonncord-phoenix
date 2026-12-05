//! MessageLogger: the logging half of Vencord's plugin of the same name
//! for Phoenix. What deleted messages said, and what edited ones said
//! before, is kept in the plugin's storage and listed on its settings page,
//! newest first.
//!
//! The host tells plugins what a message said when it is deleted or edited,
//! if Phoenix had it loaded or it arrived since. Showing deleted messages
//! and old edits in the chat itself is not done yet.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, EVENT_MESSAGE_DELETE, EVENT_MESSAGE_UPDATE, Event, Host, LogLevel, PcStr, Plugin, Status,
    TaskHandle, TimerAction, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{ids, local_time, one_line, user_name};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const OPTIONS: &[Opt] = &[
    Opt::section("Keep", ""),
    Opt::switch("deletes", "Deleted messages", "What they said", true),
    Opt::switch("edits", "Edited messages", "What they said before", true),
    Opt::section("Leave out", ""),
    Opt::switch("bots", "Bots", "Messages from bots", true),
    Opt::switch("self", "Your own messages", "", false),
    Opt::text("users", "Users", "User IDs, separated by commas", ""),
    Opt::text("channels", "Channels", "Channel IDs, separated by commas", ""),
    Opt::text("guilds", "Servers", "Server IDs, separated by commas", ""),
];

const NAMESPACE: &str = "log";
/// The most records kept; the oldest go first.
const KEPT: usize = 1000;
/// The most records listed on the settings page.
const SHOWN: usize = 30;
/// The longest text kept of one message.
const LONGEST: usize = 4000;

#[derive(Clone, Debug, PartialEq)]
struct Record {
    /// Its storage key, which sorts records by when they were made.
    key: String,
    edited: bool,
    /// When it was logged, as the local clock showed it.
    at: String,
    channel: u64,
    guild: u64,
    author: u64,
    name: String,
    before: String,
    after: String,
}

impl Record {
    fn to_json(&self) -> String {
        json!({
            "edited": self.edited, "at": self.at, "channel": self.channel.to_string(), "guild": self.guild.to_string(),
            "author": self.author.to_string(), "name": self.name, "before": self.before, "after": self.after,
        })
        .to_string()
    }

    fn from_json(key: String, bytes: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let id = |field: &str| value[field].as_str().and_then(|id| id.parse().ok()).unwrap_or(0);
        let text = |field: &str| value[field].as_str().unwrap_or_default().to_owned();
        Some(Self {
            key,
            edited: value["edited"].as_bool()?,
            at: text("at"),
            channel: id("channel"),
            guild: id("guild"),
            author: id("author"),
            name: text("name"),
            before: text("before"),
            after: text("after"),
        })
    }

    /// Its row on the settings page.
    fn row(&self) -> Row {
        let who = if self.name.is_empty() { format!("User {}", self.author) } else { self.name.clone() };
        let place = if self.guild == 0 { "DM" } else { "Server" };
        let what = if self.edited { "Edited" } else { "Deleted" };
        let subtitle = if self.edited {
            format!("{} → {}", one_line(&self.before, 140), one_line(&self.after, 140))
        } else {
            one_line(&self.before, 140)
        };
        Row::Text { title: format!("{what} · {who} · {place} · {}", self.at), subtitle }
    }
}

/// What the plugin knows of the people whose messages it saw arrive.
#[derive(Default)]
struct People {
    names: HashMap<u64, String>,
    bots: HashSet<u64>,
}

impl People {
    fn learn(&mut self, author: &Value) {
        let Some(id) = author["id"].as_str().and_then(|id| id.parse::<u64>().ok()) else { return };
        if self.names.len() > 20_000 {
            self.names.clear();
        }
        if let Some(name) = user_name(author) {
            self.names.insert(id, name.to_owned());
        }
        if author["bot"].as_bool() == Some(true) {
            self.bots.insert(id);
        }
    }
}

struct Shared {
    host: Host,
    options: Options,
    records: Mutex<VecDeque<Record>>,
    people: Mutex<People>,
    /// The page shows fewer records than are kept.
    dirty: AtomicBool,
    /// Keys made in the same millisecond still differ.
    sequence: Mutex<u64>,
}

impl Shared {
    /// Whether the options leave this message out.
    fn ignored(&self, event: &Event<'_>, edited: bool) -> bool {
        let people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        let on = |id| self.options.on(id);
        !on(if edited { "edits" } else { "deletes" })
            || (on("bots") && people.bots.contains(&event.user))
            || (on("self") && event.user != 0 && event.user == event.account)
            || ids(&self.options.text("users")).contains(&event.user)
            || ids(&self.options.text("channels")).contains(&event.channel)
            || (event.guild != 0 && ids(&self.options.text("guilds")).contains(&event.guild))
    }

    fn event(&self, event: &Event<'_>) {
        match event.kind {
            EVENT_MESSAGE_CREATE => {
                let value: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
                self.people.lock().unwrap_or_else(PoisonError::into_inner).learn(&value["author"]);
            }
            EVENT_MESSAGE_UPDATE | EVENT_MESSAGE_DELETE => self.log(event),
            _ => {}
        }
    }

    fn log(&self, event: &Event<'_>) {
        let edited = event.kind == EVENT_MESSAGE_UPDATE;
        // Phoenix did not have the message: there is nothing to keep.
        let Some(before) = event.previous else { return };
        // An update that left the text as it was (an embed loading) is not
        // an edit.
        if (edited && before == event.text) || self.ignored(event, edited) {
            return;
        }
        let value: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        // Ephemeral messages were never the conversation's.
        if value["flags"].as_u64().is_some_and(|flags| flags & 64 != 0) {
            return;
        }
        let name = self.people.lock().unwrap_or_else(PoisonError::into_inner).names.get(&event.user).cloned();
        let record = Record {
            key: self.key(),
            edited,
            at: local_time(),
            channel: event.channel,
            guild: event.guild,
            author: event.user,
            name: name.unwrap_or_default(),
            before: before.chars().take(LONGEST).collect(),
            after: if edited { event.text.chars().take(LONGEST).collect() } else { String::new() },
        };
        if let Err(status) = self.keep(&record) {
            self.host.log(LogLevel::WARN, &format!("could not keep a message: status {status}"));
            return;
        }
        self.host.log(
            LogLevel::INFO,
            &if edited {
                format!("logged an edited message ({} characters before)", before.chars().count())
            } else {
                format!("logged a deleted message ({} characters)", before.chars().count())
            },
        );
    }

    fn key(&self) -> String {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_millis() as u64);
        let mut sequence = self.sequence.lock().unwrap_or_else(PoisonError::into_inner);
        *sequence = (*sequence + 1) % 0x1_0000;
        format!("{millis:013x}{:04x}", *sequence)
    }

    /// Saves a record and lets the oldest go past `KEPT`.
    fn keep(&self, record: &Record) -> Result<(), Status> {
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        write.put(&record.key, record.to_json())?;
        let mut gone = Vec::new();
        while records.len() + 1 > KEPT {
            if let Some(old) = records.pop_front() {
                write.delete(&old.key)?;
                gone.push(old);
            }
        }
        if let Err(status) = write.commit() {
            records.extend(gone);
            return Err(status);
        }
        records.push_back(record.clone());
        self.dirty.store(true, Ordering::Release);
        Ok(())
    }

    fn load(&self) -> Result<(), Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let mut keys = read.list_prefix("")?;
        keys.sort();
        let mut records = VecDeque::new();
        for key in keys {
            let Ok(name) = String::from_utf8(key.clone()) else { continue };
            if let Some(record) = read.get(&key)?.and_then(|bytes| Record::from_json(name, &bytes)) {
                records.push_back(record);
            }
        }
        *self.records.lock().unwrap_or_else(PoisonError::into_inner) = records;
        Ok(())
    }

    fn clear(&self) -> Result<(), Status> {
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        for record in records.iter() {
            write.delete(&record.key)?;
        }
        write.commit()?;
        records.clear();
        self.dirty.store(true, Ordering::Release);
        Ok(())
    }

    /// Lists the newest records under the options.
    fn show(&self) {
        let records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let deleted = records.iter().filter(|record| !record.edited).count();
        let summary = match records.len() {
            0 => "Nothing kept yet".to_owned(),
            _ => format!("{deleted} deleted, {} edited", records.len() - deleted),
        };
        let mut rows = vec![Row::Section { title: "Kept".into(), subtitle: String::new() }, Row::Button {
            id: "clear".into(),
            title: "Messages".into(),
            subtitle: summary,
            label: "Clear".into(),
        }];
        rows.extend(records.iter().rev().take(SHOWN).map(Record::row));
        drop(records);
        let _ = self.options.set_extra(rows);
    }

    fn setting(&self, id: &str, value: u8) {
        if id == "clear" {
            if self.clear().is_err() {
                self.options.set_notice("Could not clear the kept messages.");
            }
            self.show();
        } else {
            let _ = self.options.handle(id, value);
        }
    }
}

struct MessageLogger {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for MessageLogger {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            records: Mutex::new(VecDeque::new()),
            people: Mutex::new(People::default()),
            dirty: AtomicBool::new(false),
            sequence: Mutex::new(0),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load()?;
        shared.options.publish("MessageLogger", "Keeps what deleted and edited messages said.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        let kinds = event_bit(EVENT_MESSAGE_CREATE) | event_bit(EVENT_MESSAGE_UPDATE) | event_bit(EVENT_MESSAGE_DELETE);
        shared.host.events()?.subscribe(kinds, move |event| events.event(event))?;
        // New records show on the page within seconds, without a button.
        let page = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(2), Duration::from_secs(2), move || {
            if page.dirty.swap(false, Ordering::AcqRel) {
                page.show();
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
            shared.setting(id, value);
        }
    });
}

export_plugin! {
    type: MessageLogger,
    id: "protonncord.message-logger",
    name: "MessageLogger",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips_and_reads_as_a_row() {
        let record = Record {
            key: "0001".into(),
            edited: true,
            at: "14:02, 4 Dec".into(),
            channel: 20,
            guild: 0,
            author: 40,
            name: "Ann".into(),
            before: "old  words".into(),
            after: "new".into(),
        };
        assert_eq!(Record::from_json("0001".into(), record.to_json().as_bytes()), Some(record.clone()));
        let Row::Text { title, subtitle } = record.row() else { panic!("not a text row") };
        assert_eq!(title, "Edited · Ann · DM · 14:02, 4 Dec");
        assert_eq!(subtitle, "old words → new");
    }
}
