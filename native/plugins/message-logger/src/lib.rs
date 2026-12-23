//! MessageLogger: the logging half of Vencord's plugin of the same name
//! for Phoenix. What deleted messages said, and what edited ones said
//! before, is kept in the plugin's storage and listed on its settings page,
//! newest first.
//!
//! The host tells plugins what a message said when it is deleted or edited,
//! if Phoenix had it loaded or it arrived since. Showing deleted messages
//! and old edits in the chat itself is not done yet.

mod record;

use protoncord_phoenix_api::{
    CHANNELS, CHATS, EVENT_MESSAGE_CREATE, EVENT_MESSAGE_DELETE, EVENT_MESSAGE_UPDATE, Event, Host, LogLevel, PEOPLE, PcStr,
    Plugin, SERVERS, Status, event_bit, export_plugin,
    options::{Opt, Options, Row, ids_in},
};
use protonncord_plugin_kit::{local_time, taken::take_over, user_name};
use record::{Record, cut};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const OPTIONS: &[Opt] = &[
    Opt::section("Keep", ""),
    Opt::switch("deletes", "Deleted messages", "", true),
    Opt::switch("edits", "Edited messages", "", true),
    Opt::section("Leave out", ""),
    Opt::switch("bots", "Bots", "", true),
    Opt::switch("self", "Your own messages", "", false),
    Opt::list("users", "People, chats and servers", PEOPLE | CHATS | CHANNELS | SERVERS, "Never Log"),
];

const NAMESPACE: &str = "log";
/// The most records kept; the oldest go first.
const KEPT: usize = 1000;
/// How many records the page lists at a time.
const PAGE: usize = 15;
/// The people whose names are remembered.
const PEOPLE_KNOWN: usize = 4096;
/// The messages whose attachments are remembered.
const FILES_KNOWN: usize = 1000;
/// What is logged within this long of a record being saved is saved
/// together: each time writes the whole log, and many messages can be
/// deleted at once.
const TOGETHER: Duration = Duration::from_secs(2);

// The page's own rows.
const SEARCH: &str = "search";
const OLDER: &str = "older";
const NEWEST: &str = "newest";
const CLEAR: &str = "clear";

/// What the plugin knows of messages it saw arrive: Discord says of a
/// deleted one only its ID.
#[derive(Default)]
struct Seen {
    /// Names, and whether each is a bot's.
    people: HashMap<u64, (String, bool)>,
    files: HashMap<u64, String>,
    /// The messages in `files`, oldest first.
    order: VecDeque<u64>,
}

impl Seen {
    fn learn(&mut self, id: u64, author: &Value) {
        let Some(name) = user_name(author).filter(|_| id != 0) else { return };
        if self.people.len() >= PEOPLE_KNOWN {
            self.people.clear();
        }
        self.people.insert(id, (name.to_owned(), author["bot"].as_bool() == Some(true)));
    }

    fn attach(&mut self, message: u64, attachments: &Value) {
        let names: Vec<&str> = attachments.as_array().into_iter().flatten().filter_map(|file| file["filename"].as_str()).collect();
        if names.is_empty() || self.files.insert(message, names.join(", ")).is_some() {
            return;
        }
        self.order.push_back(message);
        if self.order.len() > FILES_KNOWN
            && let Some(oldest) = self.order.pop_front()
        {
            self.files.remove(&oldest);
        }
    }

    fn is_bot(&self, user: u64) -> bool {
        self.people.get(&user).is_some_and(|(_, bot)| *bot)
    }
}

/// The log, and what of it is not in storage yet.
#[derive(Default)]
struct Log {
    records: VecDeque<Record>,
    put: Vec<Record>,
    delete: Vec<String>,
    /// Whether something was saved a moment ago, and what comes now waits.
    waits: bool,
}

impl Log {
    fn add(&mut self, record: Record) {
        self.put.push(record.clone());
        self.records.push_back(record);
        while self.records.len() > KEPT {
            let Some(old) = self.records.pop_front() else { break };
            let unsaved = self.put.len();
            self.put.retain(|record| record.key != old.key);
            if self.put.len() == unsaved {
                self.delete.push(old.key);
            }
        }
    }
}

/// What part of the log the page lists.
#[derive(Default)]
struct View {
    search: String,
    /// How many of the newest are passed over.
    from: usize,
}

/// The page's rows for the log, newest first. None while it is empty.
fn rows(records: &VecDeque<Record>, view: &View) -> Vec<Row> {
    if records.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![Row::Field {
        id: SEARCH.into(),
        title: String::new(),
        subtitle: String::new(),
        value: view.search.clone(),
        hint: String::new(),
        search: true,
    }];
    let words: Vec<String> = view.search.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let found: Vec<&Record> = records.iter().rev().filter(|record| record.has(&words)).collect();
    if found.is_empty() {
        rows.push(Row::Text { title: "Nothing found".into(), subtitle: String::new() });
    }
    let from = if view.from < found.len() { view.from } else { 0 };
    let to = found.len().min(from + PAGE);
    rows.extend(found[from..to].iter().flat_map(|record| record.rows()));
    let button = |id: &str, label: &str| Row::Button {
        id: id.into(),
        title: format!("{} to {to} of {}", from + 1, found.len()),
        subtitle: String::new(),
        label: label.into(),
    };
    if to < found.len() {
        rows.push(button(OLDER, "Older"));
    } else if from > 0 {
        rows.push(button(NEWEST, "Newest"));
    }
    rows
}

struct Shared {
    host: Host,
    options: Options,
    log: Mutex<Log>,
    seen: Mutex<Seen>,
    view: Mutex<View>,
    /// Keys made in the same millisecond still differ.
    sequence: Mutex<u64>,
}

impl Shared {
    /// Whether the options leave this message out.
    fn ignored(&self, event: &Event<'_>, edited: bool) -> bool {
        let on = |id| self.options.on(id);
        if !on(if edited { "edits" } else { "deletes" })
            || (on("self") && event.user != 0 && event.user == event.account)
            || (on("bots") && self.seen.lock().unwrap_or_else(PoisonError::into_inner).is_bot(event.user))
        {
            return true;
        }
        let left_out = self.options.ids("users");
        [event.user, event.channel, event.guild].iter().any(|id| *id != 0 && left_out.contains(id))
    }

    fn event(self: &Arc<Self>, event: &Event<'_>) {
        match event.kind {
            EVENT_MESSAGE_CREATE => self.learn(event),
            EVENT_MESSAGE_UPDATE | EVENT_MESSAGE_DELETE => self.log(event),
            _ => {}
        }
    }

    /// Most messages teach nothing: their author is known and they have no
    /// files.
    fn learn(&self, event: &Event<'_>) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let new = !seen.people.contains_key(&event.user);
        let files = event.json.contains("\"filename\"");
        if !new && !files {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(event.json) else { return };
        if new {
            seen.learn(event.user, &value["author"]);
        }
        if files {
            seen.attach(event.message, &value["attachments"]);
        }
    }

    fn log(self: &Arc<Self>, event: &Event<'_>) {
        let edited = event.kind == EVENT_MESSAGE_UPDATE;
        // Phoenix did not have the message: there is nothing to keep.
        let Some(before) = event.previous else { return };
        // An update that left the text as it was (an embed loading) is not
        // an edit.
        if edited && before == event.text {
            return;
        }
        let value: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        // Ephemeral messages were never the conversation's.
        if value["flags"].as_u64().is_some_and(|flags| flags & 64 != 0) {
            return;
        }
        // An edit of a message from before Phoenix started says who wrote it.
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).learn(event.user, &value["author"]);
        if self.ignored(event, edited) {
            return;
        }
        let (name, files) = {
            let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            let name = seen.people.get(&event.user).map(|(name, _)| name.clone()).unwrap_or_default();
            (name, seen.files.get(&event.message).filter(|_| !edited).cloned().unwrap_or_default())
        };
        self.keep(Record {
            key: self.key(),
            edited,
            at: local_time(),
            channel: event.channel,
            guild: event.guild,
            author: event.user,
            own: event.user != 0 && event.user == event.account,
            name: cut(&name),
            before: cut(before),
            after: if edited { cut(event.text) } else { String::new() },
            files: cut(&files),
        });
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

    /// Adds a record, and saves and shows it now, or with those that come
    /// in the next moment.
    fn keep(self: &Arc<Self>, record: Record) {
        {
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            log.add(record);
            if std::mem::replace(&mut log.waits, true) {
                return;
            }
        }
        self.save();
        self.show();
        self.save_later();
    }

    fn save_later(self: &Arc<Self>) {
        let shared = Arc::clone(self);
        let task = self.host.tasks().and_then(|tasks| {
            tasks.after(TOGETHER, move || {
                {
                    let mut log = shared.log.lock().unwrap_or_else(PoisonError::into_inner);
                    if log.put.is_empty() && log.delete.is_empty() {
                        log.waits = false;
                        return;
                    }
                }
                shared.save();
                shared.show();
                shared.save_later();
            })
        });
        match task {
            // The host ends it with the plugin.
            Ok(task) => task.detach(),
            Err(_) => self.log.lock().unwrap_or_else(PoisonError::into_inner).waits = false,
        }
    }

    /// Writes what is not in storage yet.
    fn save(&self) {
        let (put, delete) = {
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            (std::mem::take(&mut log.put), std::mem::take(&mut log.delete))
        };
        let write = || {
            let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
            for record in &put {
                write.put(&record.key, record.to_json())?;
            }
            for key in &delete {
                write.delete(key)?;
            }
            write.commit()
        };
        if let Err(status) = write() {
            // They stay on the page until Phoenix closes.
            self.host.log(LogLevel::WARN, &format!("could not save the log: status {status}"));
        }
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
        self.log.lock().unwrap_or_else(PoisonError::into_inner).records = records;
        Ok(())
    }

    fn clear(&self) -> Result<(), Status> {
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        for key in log.records.iter().map(|record| &record.key).chain(&log.delete) {
            write.delete(key)?;
        }
        write.commit()?;
        *log = Log { waits: log.waits, ..Log::default() };
        Ok(())
    }

    /// Lists the log before the options, and after them what clears it.
    fn show(&self) {
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let lead = rows(&log.records, &self.view.lock().unwrap_or_else(PoisonError::into_inner));
        let deleted = log.records.iter().filter(|record| !record.edited).count();
        let edited = log.records.len() - deleted;
        drop(log);
        let clear = Row::Button {
            id: CLEAR.into(),
            title: "Kept messages".into(),
            subtitle: format!("{deleted} deleted, {edited} edited"),
            label: "Clear".into(),
        };
        let _ = self.options.set_rows(lead, if deleted + edited == 0 { Vec::new() } else { vec![clear] });
    }

    fn setting(&self, id: &str, value: u8) {
        let view = || self.view.lock().unwrap_or_else(PoisonError::into_inner);
        match id {
            SEARCH => {
                let search = self.options.settings().input_text(SEARCH, 0).unwrap_or_default();
                *view() = View { search, from: 0 };
            }
            OLDER => view().from += PAGE,
            NEWEST => view().from = 0,
            CLEAR => {
                *view() = View::default();
                if self.clear().is_err() {
                    self.options.set_notice("Could not clear the kept messages.");
                }
            }
            _ => {
                let _ = self.options.handle(id, value);
                return;
            }
        }
        self.show();
    }
}

struct MessageLogger {
    shared: Arc<Shared>,
}

impl Plugin for MessageLogger {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            log: Mutex::default(),
            seen: Mutex::default(),
            view: Mutex::default(),
            sequence: Mutex::new(0),
        };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        // There was a list for each of these.
        take_over(shared.host, &["channels", "guilds"], |old| {
            let mut ids = shared.options.ids("users");
            ids.extend(old.iter().flat_map(|list| ids_in(list)));
            let list = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
            shared.options.set_text("users", &list).is_ok()
        })?;
        shared.load()?;
        shared.options.publish("MessageLogger", "Keeps what deleted and edited messages said.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        let kinds = event_bit(EVENT_MESSAGE_CREATE) | event_bit(EVENT_MESSAGE_UPDATE) | event_bit(EVENT_MESSAGE_DELETE);
        shared.host.events()?.subscribe(kinds, move |event| events.event(event))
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
            shared.setting(id, value);
        }
    });
}

export_plugin! {
    type: MessageLogger,
    id: "protonncord.message-logger",
    name: "MessageLogger",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn deleted(key: usize, before: &str) -> Record {
        Record { key: format!("{key:04}"), before: before.into(), name: "Ann".into(), ..Record::default() }
    }

    fn titles(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Tagged(tag, row) => format!("{tag}: {}", titles(std::slice::from_ref(row))[0]),
                Row::Text { title, subtitle } => format!("{title}{subtitle}"),
                Row::Button { title, label, .. } => format!("{title} [{label}]"),
                Row::Field { .. } => "search".into(),
                _ => panic!("another row"),
            })
            .collect()
    }

    #[test]
    fn the_page_lists_the_newest_first_and_the_rest_in_turn() {
        assert!(rows(&VecDeque::new(), &View::default()).is_empty());
        let records: VecDeque<Record> = (0..20).map(|key| deleted(key, &format!("text {key}"))).collect();
        let first = titles(&rows(&records, &View::default()));
        assert_eq!(first.len(), PAGE + 2);
        assert!(first[0] == "search" && first[1].starts_with("Deleted: ") && first[1].ends_with("text 19"), "{first:?}");
        assert_eq!(first[PAGE + 1], "1 to 15 of 20 [Older]");
        let last = titles(&rows(&records, &View { from: PAGE, ..View::default() }));
        assert_eq!(last.last().unwrap(), "16 to 20 of 20 [Newest]");
        let found = titles(&rows(&records, &View { search: "ANN 7".into(), from: 0 }));
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(titles(&rows(&records, &View { search: "none".into(), from: 0 })), ["search", "Nothing found"]);
    }

    #[test]
    fn the_oldest_go_and_only_saved_ones_are_deleted() {
        let mut log = Log { records: (0..KEPT).map(|key| deleted(key, "x")).collect(), ..Log::default() };
        log.add(deleted(KEPT, "new"));
        assert_eq!((log.records.len(), log.put.len(), &log.delete[..]), (KEPT, 1, &["0000".to_owned()][..]));
        // More at once than are kept: those never saved need no deleting.
        for key in 0..KEPT + 5 {
            log.add(deleted(KEPT + 1 + key, "new"));
        }
        assert_eq!((log.records.len(), log.put.len(), log.delete.len()), (KEPT, KEPT, KEPT));
    }

    #[test]
    fn who_wrote_and_what_was_attached_is_remembered() {
        let mut seen = Seen::default();
        seen.learn(40, &json!({"id": "40", "username": "ann", "global_name": "Ann"}));
        seen.learn(41, &json!({"id": "41", "username": "beep", "bot": true}));
        seen.learn(42, &Value::Null);
        assert_eq!(seen.people.get(&40).map(|(name, _)| name.as_str()), Some("Ann"));
        assert!(seen.is_bot(41) && !seen.is_bot(40) && !seen.is_bot(42));
        seen.attach(1, &json!([{"filename": "cat.png"}, {"filename": "dog.png"}]));
        seen.attach(2, &json!([]));
        assert_eq!(seen.files.get(&1).map(String::as_str), Some("cat.png, dog.png"));
        for message in 2..=FILES_KNOWN as u64 + 1 {
            seen.attach(message, &json!([{"filename": "a"}]));
        }
        assert_eq!((seen.files.len(), seen.files.contains_key(&1)), (FILES_KNOWN, false));
    }
}
