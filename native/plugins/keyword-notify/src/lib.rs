//! KeywordNotify: Equicord's plugin of the same name for Phoenix. A message
//! that has one of your keywords shows a notification and is kept on the
//! plugin's page, newest first.
//!
//! The keywords are a table on the page: each is a word or a few, found as
//! whole words whatever their capitals, or a regex, `/pattern/flags`, with
//! the flags `i`, `m` and `s`. They are looked for in a message's text and
//! in its embeds' titles, descriptions and fields. Keywords an earlier
//! version kept in `keywords.json` are taken from there once. Your own
//! messages are matched but never notified or kept.

mod keywords;

use keywords::{Keywords, looked_at};
use protoncord_phoenix_api::{
    CHANNELS, CHATS, EVENT_MESSAGE_CREATE, EVENT_MESSAGE_UPDATE, Event, Events, Host, LogLevel, PEOPLE, PcStr, Plugin,
    SERVERS, Status, event_bit, export_plugin,
    options::{Opt, Options, Row, table_text},
};
use protonncord_plugin_kit::{local_time, one_line, pings, saved::that_fit, snowflake, user_name};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    ffi::c_void,
    fs,
    path::Path,
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::SystemTime,
};

const OPTIONS: &[Opt] = &[
    Opt::table("keywords", "", &["Keyword, or /regex/i"]),
    Opt::list("only", "Only from", PEOPLE | CHATS | CHANNELS | SERVERS, ""),
    Opt::list("never", "Never from", PEOPLE | CHATS | CHANNELS | SERVERS, "Ignore Keywords"),
    Opt::switch("bots", "From bots too", "", false),
    Opt::switch("notify", "Notifications", "", true),
];

const NAMESPACE: &str = "inbox";
/// The most matches kept, as the original's default.
const KEPT: usize = 50;
/// The longest text of a match kept, and shown in a notification.
const LONGEST: usize = 200;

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
            message: snowflake(&value["message"]),
            at: text("at"),
            name: text("name"),
            guild: snowflake(&value["guild"]),
            found: text("found"),
            text: text("text"),
        })
    }

    fn row(&self) -> Row {
        let place = if self.guild == 0 { "DM" } else { "Server" };
        Row::Text { title: format!("{} · {place} · {}", self.name, self.at), subtitle: one_line(&self.text, 140) }.tagged(&short(&self.found))
    }
}

/// What was found, as the tag of a row has room for: 60 bytes.
fn short(found: &str) -> String {
    let mut tag = String::new();
    for letter in found.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        if tag.len() + letter.len_utf8() > 40 {
            tag.push('\u{2026}');
            break;
        }
        tag.push(letter);
    }
    tag
}

struct Shared {
    host: Host,
    options: Options,
    events: Events,
    keywords: RwLock<Arc<Keywords>>,
    inbox: Mutex<VecDeque<Match>>,
    sequence: Mutex<u64>,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        let keywords = Arc::clone(&self.keywords.read().unwrap_or_else(PoisonError::into_inner));
        if keywords.is_empty() {
            return;
        }
        let in_text = keywords.find(event.text);
        // Few messages have a keyword or an embed: only they are parsed.
        let embeds = event.json.contains("\"embeds\"") && !event.json.contains("\"embeds\":[]");
        if in_text.is_none() && !embeds {
            return;
        }
        let only = self.options.ids("only");
        if !looked_at([event.channel, event.guild, event.user], &only, &self.options.ids("never")) {
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(event.json) else { return };
        let Some(found) = in_text.or_else(|| keywords.find_in_embeds(&message)) else { return };
        if event.user == event.account {
            self.host.log(LogLevel::INFO, "a keyword matched one of your own messages");
            return;
        }
        // A bot picked by name is one to look at.
        if message["author"]["bot"].as_bool() == Some(true) && !self.options.on("bots") && !only.contains(&event.user) {
            return;
        }
        // An edit of a message already kept is not a second match.
        if self.inbox.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|kept| kept.message == event.message) {
            return;
        }
        let text = pings::said(&message, LONGEST);
        let record = Match {
            key: self.key(),
            message: event.message,
            at: local_time(),
            name: user_name(&message["author"]).unwrap_or("Someone").to_owned(),
            guild: event.guild,
            found,
            text,
        };
        if self.keep(&record).is_err() {
            self.host.log(LogLevel::WARN, "could not keep a match");
        }
        if self.options.on("notify") {
            let title = format!("{}: {}", record.name, short(&record.found));
            if let Err(status) = self.events.notify(&title, &record.text, "", 0) {
                self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
            }
        }
        self.host.log(LogLevel::INFO, "a keyword matched a message");
        self.show();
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
        let extra = (inbox.len() + 1).saturating_sub(KEPT);
        for old in inbox.iter().take(extra) {
            write.delete(&old.key)?;
        }
        write.commit()?;
        inbox.drain(..extra);
        inbox.push_back(record.clone());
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

    /// Takes the keywords of the file an earlier version kept them in,
    /// once.
    fn import(&self, folder: &Path) {
        let file = folder.join(keywords::FILE);
        let Ok(text) = fs::read_to_string(&file) else { return };
        let Some(old) = keywords::from_file(&text) else {
            self.host.log(LogLevel::WARN, "keywords.json cannot be read; its keywords are not used");
            return;
        };
        if self.options.rows("keywords").is_empty() && !old.keywords.is_empty() {
            // The keywords last: once they are there, this is not done again.
            let kept = that_fit(&old.keywords);
            let taken = self
                .options
                .set_text("only", &old.only)
                .and_then(|_| self.options.set_text("never", &old.never))
                .and_then(|_| self.options.set_switch("bots", old.bots))
                .and_then(|_| self.options.set_text("keywords", &table_text(kept)));
            if taken.is_err() {
                self.host.log(LogLevel::WARN, "the keywords in keywords.json could not be kept");
                return;
            }
            if kept.len() < old.keywords.len() {
                let left = old.keywords.len() - kept.len();
                self.options.set_notice(&format!("{left} keywords did not fit. keywords.imported.json has them."));
            }
            if old.merged {
                self.host.log(LogLevel::INFO, "the keywords of keywords.json had lists of their own; they share them now");
            }
        }
        let _ = fs::rename(&file, folder.join("keywords.imported.json"));
    }

    /// Uses the keywords as the table has them now.
    fn read(&self) {
        let keywords = Keywords::new(&self.options.rows("keywords"));
        *self.keywords.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(keywords);
        self.show();
    }

    /// The regexes that cannot be read, then the matches, newest first.
    fn show(&self) {
        let keywords = Arc::clone(&self.keywords.read().unwrap_or_else(PoisonError::into_inner));
        let problem = |(keyword, why): &(String, String)| Row::Text { title: one_line(keyword, 60), subtitle: why.clone() };
        let mut rows: Vec<Row> = keywords.problems.iter().take(50).map(problem).collect();
        rows.push(Row::Section { title: "Matches".into(), subtitle: String::new() });
        let inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        rows.push(match inbox.len() {
            0 => Row::Text { title: "No matches yet".into(), subtitle: String::new() },
            count => Row::Button {
                id: "clear".into(),
                title: if count == 1 { "1 match".to_owned() } else { format!("{count} matches") },
                subtitle: String::new(),
                label: "Clear".into(),
            },
        });
        rows.extend(inbox.iter().rev().map(Match::row));
        drop(inbox);
        let _ = self.options.set_extra(rows);
    }

    fn setting(&self, id: &str, value: u8) {
        if id == "clear" {
            self.options.set_notice(if self.clear().is_ok() { "" } else { "The matches could not be cleared." });
            self.show();
        } else if self.options.handle(id, value) == Ok(true) && id == "keywords" {
            self.read();
        }
    }
}

struct KeywordNotify {
    shared: Arc<Shared>,
}

impl Plugin for KeywordNotify {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            events: host.events()?,
            keywords: RwLock::new(Arc::new(Keywords::default())),
            inbox: Mutex::new(VecDeque::new()),
            sequence: Mutex::new(0),
        };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load()?;
        shared.options.publish("KeywordNotify", "Notifies you of messages that have your keywords.")?;
        shared.import(&shared.host.data_dir()?);
        shared.read();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared
            .events
            .subscribe(event_bit(EVENT_MESSAGE_CREATE) | event_bit(EVENT_MESSAGE_UPDATE), move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
        let _ = self.shared.events.unsubscribe();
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
    capabilities: ["events", "settings", "storage"]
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
        let Row::Tagged(tag, row) = record.row() else { panic!("no tag") };
        let Row::Text { title, subtitle } = *row else { panic!("not a text row") };
        assert_eq!((title.as_str(), subtitle.as_str(), tag.as_str()), ("Ann · Server · 14:02, 4 Dec", "hi proton", "proton"));
    }

    #[test]
    fn a_tag_has_room_for_what_was_found() {
        assert_eq!(short("be  right\nback"), "be right back");
        assert_eq!(short(&"猫".repeat(30)).len(), 13 * 3 + 3);
        assert!(short(&"a".repeat(200)).len() <= 60);
    }
}
