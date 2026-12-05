//! KeywordNotify: Equicord's plugin of the same name for Phoenix. A message
//! that matches one of your keywords shows a notification and is kept in
//! the plugin's inbox, its settings page, newest first.
//!
//! The keywords are in `keywords.json` in the plugin's data folder, which
//! the settings page opens in Notepad:
//!
//! ```json
//! { "keywords": [
//!   { "regex": "protonn?", "ignore_case": true, "ignore_bots": true,
//!     "whitelist": [], "blacklist": [], "list_priority": "blacklist" }
//! ] }
//! ```
//!
//! Each keyword is a regular expression, matched against a message's text
//! and its embeds' titles, descriptions and fields. The lists hold channel,
//! user or server IDs: a keyword with a whitelist looks only there, and
//! never at what its blacklist holds; `list_priority` says which wins when
//! a message is on both. Bots are left out unless they are whitelisted.
//! Your own messages are matched but never notified or kept.

mod keywords;

use keywords::{Keywords, Message};
use protoncord_phoenix_api::{
    Desktop, EVENT_MESSAGE_CREATE, EVENT_MESSAGE_UPDATE, Event, Events, Host, LogLevel, PcStr, Plugin, Status,
    TaskHandle, TimerAction, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{local_time, one_line, user_name};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Keywords", ""),
    Opt::switch("notify", "Notifications", "One for each message that matches", true),
    Opt::switch("sound", "Sound", "With each notification", true),
];

const NAMESPACE: &str = "inbox";
/// The most matches kept, as the original's default.
const KEPT: usize = 50;
/// The largest keywords file read.
const FILE_LIMIT: u64 = 1024 * 1024;
const SOUND: &str = "Windows Notify Messaging.wav";

/// A file's size and time, or `None` while there is no such file.
type Stamp = Option<(u64, Option<SystemTime>)>;

#[derive(Clone, Debug, PartialEq)]
struct Match {
    key: String,
    message: u64,
    at: String,
    name: String,
    guild: u64,
    found: String,
    text: String,
}

impl Match {
    fn to_json(&self) -> String {
        json!({"message": self.message.to_string(), "at": self.at, "name": self.name, "guild": self.guild.to_string(),
               "found": self.found, "text": self.text})
        .to_string()
    }

    fn from_json(key: String, bytes: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let text = |field: &str| value[field].as_str().unwrap_or_default().to_owned();
        Some(Self {
            key,
            message: protonncord_plugin_kit::snowflake(&value["message"]),
            at: text("at"),
            name: text("name"),
            guild: protonncord_plugin_kit::snowflake(&value["guild"]),
            found: text("found"),
            text: text("text"),
        })
    }

    fn row(&self) -> Row {
        let place = if self.guild == 0 { "DM" } else { "Server" };
        Row::Text {
            title: format!("{} · {} · {place} · {}", one_line(&self.found, 30), self.name, self.at),
            subtitle: one_line(&self.text, 140),
        }
    }
}

struct Shared {
    host: Host,
    options: Options,
    desktop: Desktop,
    events: Events,
    path: PathBuf,
    keywords: RwLock<Arc<Keywords>>,
    inbox: Mutex<VecDeque<Match>>,
    seen: Mutex<Option<Stamp>>,
    dirty: AtomicBool,
    sequence: Mutex<u64>,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        let Ok(json) = serde_json::from_str::<Value>(event.json) else { return };
        // An update without new text (an embed loading) has nothing new.
        if event.kind == EVENT_MESSAGE_UPDATE && json.get("content").is_none() && json.get("embeds").is_none() {
            return;
        }
        let (author, bot) = keywords::author(&json);
        let author = if author == 0 { event.user } else { author };
        let keywords = Arc::clone(&self.keywords.read().unwrap_or_else(PoisonError::into_inner));
        let message = Message { channel: event.channel, guild: event.guild, author, bot, json: &json };
        let Some(found) = keywords.matches(&message) else { return };
        if author == event.account {
            self.host.log(LogLevel::INFO, "a keyword matched one of your own messages");
            return;
        }
        let name = user_name(&json["author"]).unwrap_or("Someone").to_owned();
        {
            let inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
            // An edit of a message already kept is not a second match.
            if inbox.iter().any(|kept| kept.message == event.message) {
                return;
            }
        }
        let record = Match {
            key: self.key(),
            message: event.message,
            at: local_time(),
            name: name.clone(),
            guild: event.guild,
            found,
            text: event.text.chars().take(2000).collect(),
        };
        if self.keep(&record).is_err() {
            self.host.log(LogLevel::WARN, "could not keep a match");
        }
        if self.options.on("notify") {
            let volume = if self.options.on("sound") { 100 } else { 0 };
            let body = one_line(event.text, 200);
            if let Err(status) = self.events.notify(&format!("Keyword from {name}"), &body, SOUND, volume) {
                self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
            }
        }
        self.host.log(LogLevel::INFO, "a keyword matched a message");
    }

    fn key(&self) -> String {
        let millis = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64);
        let mut sequence = self.sequence.lock().unwrap_or_else(PoisonError::into_inner);
        *sequence = (*sequence + 1) % 0x1_0000;
        format!("{millis:013x}{:04x}", *sequence)
    }

    fn keep(&self, record: &Match) -> Result<(), Status> {
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        write.put(&record.key, record.to_json())?;
        let mut gone = Vec::new();
        while inbox.len() + 1 > KEPT {
            if let Some(old) = inbox.pop_front() {
                write.delete(&old.key)?;
                gone.push(old);
            }
        }
        if let Err(status) = write.commit() {
            for old in gone.into_iter().rev() {
                inbox.push_front(old);
            }
            return Err(status);
        }
        inbox.push_back(record.clone());
        self.dirty.store(true, Ordering::Release);
        Ok(())
    }

    fn load(&self) -> Result<(), Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let mut keys = read.list_prefix("")?;
        keys.sort();
        let mut inbox = VecDeque::new();
        for key in keys {
            let Ok(name) = String::from_utf8(key.clone()) else { continue };
            if let Some(record) = read.get(&key)?.and_then(|bytes| Match::from_json(name, &bytes)) {
                inbox.push_back(record);
            }
        }
        *self.inbox.lock().unwrap_or_else(PoisonError::into_inner) = inbox;
        Ok(())
    }

    fn clear(&self) -> Result<(), Status> {
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        for record in inbox.iter() {
            write.delete(&record.key)?;
        }
        write.commit()?;
        inbox.clear();
        Ok(())
    }

    /// Whether the keywords file is another than when this was last asked.
    fn file_changed(&self) -> bool {
        let stamp = fs::metadata(&self.path).ok().map(|meta| (meta.len(), meta.modified().ok()));
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).replace(stamp) != Some(stamp)
    }

    fn reload(&self) {
        let keywords = match read(&self.path) {
            Ok(Some(text)) => Keywords::parse(&text),
            Ok(None) => Keywords::default(),
            Err(problem) => Keywords::failed(problem),
        };
        *self.keywords.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(keywords);
        self.show();
    }

    /// The keywords file's row, then the inbox, newest first.
    fn show(&self) {
        let keywords = Arc::clone(&self.keywords.read().unwrap_or_else(PoisonError::into_inner));
        let active = match keywords.active() {
            0 => "None active".to_owned(),
            count => format!("{count} active"),
        };
        let mut rows =
            vec![Row::Button { id: "edit".into(), title: keywords::FILE.into(), subtitle: active, label: "Edit keywords".into() }];
        if let Some(problem) = &keywords.problem {
            rows.push(Row::Text { title: "Keywords file".into(), subtitle: problem.clone() });
        }
        let inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        let summary = match inbox.len() {
            0 => "No matches yet".to_owned(),
            1 => "1 match".to_owned(),
            count => format!("{count} matches"),
        };
        rows.push(Row::Section { title: "Inbox".into(), subtitle: String::new() });
        rows.push(Row::Button { id: "clear".into(), title: "Matches".into(), subtitle: summary, label: "Clear".into() });
        rows.extend(inbox.iter().rev().map(Match::row));
        drop(inbox);
        let _ = self.options.set_extra(rows);
    }

    fn setting(&self, id: &str, value: u8) {
        match id {
            "edit" => {
                let opened = write_starter(&self.path).is_ok() && self.desktop.edit_file(keywords::FILE).is_ok();
                self.options.set_notice(if opened { "" } else { "Could not open keywords.json." });
            }
            "clear" => {
                if self.clear().is_err() {
                    self.options.set_notice("Could not clear the inbox.");
                }
                self.show();
            }
            _ => {
                let _ = self.options.handle(id, value);
            }
        }
    }
}

/// The keywords file's text, or `None` while there is no file.
fn read(path: &Path) -> Result<Option<String>, &'static str> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not read keywords.json."),
    };
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes).map_err(|_| "Could not read keywords.json.")?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err("keywords.json is larger than 1 MB.");
    }
    String::from_utf8(bytes).map(Some).map_err(|_| "keywords.json is not UTF-8 text.")
}

fn write_starter(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(mut file) => file.write_all(keywords::STARTER.as_bytes()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

struct KeywordNotify {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for KeywordNotify {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            desktop: host.desktop()?,
            events: host.events()?,
            path: host.data_dir()?.join(keywords::FILE),
            keywords: RwLock::new(Arc::new(Keywords::default())),
            inbox: Mutex::new(VecDeque::new()),
            seen: Mutex::new(None),
            dirty: AtomicBool::new(false),
            sequence: Mutex::new(0),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        if write_starter(&shared.path).is_err() {
            shared.host.log(LogLevel::WARN, "could not write the starter keywords.json");
        }
        shared.load()?;
        shared.options.publish("KeywordNotify", "Notifies you of messages that match your keywords.")?;
        shared.file_changed();
        shared.reload();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared
            .events
            .subscribe(event_bit(EVENT_MESSAGE_CREATE) | event_bit(EVENT_MESSAGE_UPDATE), move |event| events.event(event))?;
        // Saved keywords and new matches show within seconds, without a button.
        let watcher = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(2), Duration::from_secs(2), move || {
            if watcher.file_changed() {
                watcher.reload();
            } else if watcher.dirty.swap(false, Ordering::AcqRel) {
                watcher.show();
            }
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        let _ = self.shared.events.unsubscribe();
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
    type: KeywordNotify,
    id: "protonncord.keyword-notify",
    name: "KeywordNotify",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_round_trips_and_reads_as_a_row() {
        let record = Match {
            key: "1".into(),
            message: 5,
            at: "14:02, 4 Dec".into(),
            name: "Ann".into(),
            guild: 3,
            found: "proton".into(),
            text: "hi proton".into(),
        };
        assert_eq!(Match::from_json("1".into(), record.to_json().as_bytes()), Some(record.clone()));
        let Row::Text { title, subtitle } = record.row() else { panic!("not a text row") };
        assert_eq!((title.as_str(), subtitle.as_str()), ("proton · Ann · Server · 14:02, 4 Dec", "hi proton"));
    }
}
