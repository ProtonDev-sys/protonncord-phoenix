//! IRememberYou: Equicord's plugin of the same name for Phoenix. Keeps
//! everyone you talk with in DMs and group DMs, and your friends, in the
//! plugin's storage, so their names and IDs are still there if a friend,
//! a DM or the account itself is lost.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, EVENT_READY, Event, Host, LogLevel, NAMED_CHANNEL, NAMED_USER, PcStr, Plugin, Status,
    TaskHandle, TimerAction, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{Named, local_time, user_name};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const OPTIONS: &[Opt] = &[
    Opt::section("Remember", ""),
    Opt::switch("friends", "Friends", "", true),
    Opt::switch("dms", "People in your DMs", "And group DMs", true),
    Opt::switch("bots", "Bots", "", false),
];

const NAMESPACE: &str = "people";
/// The most people listed on the settings page.
const SHOWN: usize = 30;

/// Someone remembered.
#[derive(Clone, Debug, Default, PartialEq)]
struct Person {
    name: String,
    username: String,
    /// "Friend", "DM" or a group's name.
    via: String,
    /// When they were last seen, as the local clock showed it.
    seen: String,
}

impl Person {
    fn to_json(&self) -> String {
        json!({"name": self.name, "username": self.username, "via": self.via, "seen": self.seen}).to_string()
    }

    fn from_json(bytes: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let text = |field: &str| value[field].as_str().unwrap_or_default().to_owned();
        Some(Self { name: text("name"), username: text("username"), via: text("via"), seen: text("seen") })
    }

    fn row(&self, id: u64) -> Row {
        let username = if self.username.is_empty() || self.username == self.name { String::new() } else { format!(" · @{}", self.username) };
        Row::Text { title: format!("{}{username}", self.name), subtitle: format!("{} · ID {id} · {}", self.via, self.seen) }
    }
}

/// Folds what is known now into what was remembered: a new name replaces
/// an old one, and nobody is forgotten. Returns whether anything changed.
fn remember(people: &mut BTreeMap<u64, Person>, id: u64, person: Person) -> bool {
    if id == 0 || person.name.is_empty() {
        return false;
    }
    match people.get_mut(&id) {
        Some(known) if known.name == person.name && (person.username.is_empty() || known.username == person.username) => false,
        Some(known) => {
            known.name = person.name;
            if !person.username.is_empty() {
                known.username = person.username;
            }
            known.seen = person.seen;
            true
        }
        None => {
            people.insert(id, person);
            true
        }
    }
}

struct Shared {
    host: Host,
    options: Options,
    people: Mutex<BTreeMap<u64, Person>>,
    /// Who changed since the last save.
    changed: Mutex<Vec<u64>>,
    dirty: AtomicBool,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        match event.kind {
            EVENT_READY => self.ready(),
            EVENT_MESSAGE_CREATE if event.guild == 0 && self.options.on("dms") => {
                let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
                if event.user == event.account || (message["author"]["bot"].as_bool() == Some(true) && !self.options.on("bots")) {
                    return;
                }
                let Some(name) = user_name(&message["author"]) else { return };
                let username = message["author"]["username"].as_str().unwrap_or_default().to_owned();
                self.take(event.user, Person { name: name.to_owned(), username, via: "DM".into(), seen: local_time() });
            }
            _ => {}
        }
    }

    /// Discord is ready: remembers friends and everyone in DMs.
    fn ready(&self) {
        let Ok(events) = self.host.events() else { return };
        let users = events.list(NAMED_USER).map(|json| Named::parse_list(&json)).unwrap_or_default();
        let channels = events.list(NAMED_CHANNEL).map(|json| Named::parse_list(&json)).unwrap_or_default();
        let now = local_time();
        let person = |user: &Named, via: &str| Person { name: user.shown("User"), username: user.username.clone(), via: via.to_owned(), seen: now.clone() };
        if self.options.on("friends") {
            for user in users.iter().filter(|user| user.kind == 1) {
                self.take(user.id, person(user, "Friend"));
            }
        }
        if self.options.on("dms") {
            for channel in &channels {
                let via = if channel.kind == 3 { channel.shown("Group") } else { "DM".to_owned() };
                for &recipient in &channel.recipients {
                    let Some(user) = events.lookup(NAMED_USER, recipient).ok().and_then(|json| Named::parse(&json)) else { continue };
                    if user.bot && !self.options.on("bots") {
                        continue;
                    }
                    self.take(recipient, person(&user, &via));
                }
            }
        }
        let count = self.people.lock().unwrap_or_else(PoisonError::into_inner).len();
        self.host.log(LogLevel::INFO, &format!("remembers {count} people"));
        self.save();
    }

    fn take(&self, id: u64, person: Person) {
        let mut people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        if remember(&mut people, id, person) {
            self.changed.lock().unwrap_or_else(PoisonError::into_inner).push(id);
            self.dirty.store(true, Ordering::Release);
        }
    }

    /// Saves who changed, and shows them.
    fn save(&self) {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let changed = std::mem::take(&mut *self.changed.lock().unwrap_or_else(PoisonError::into_inner));
        let people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = (|| {
            let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
            for id in &changed {
                if let Some(person) = people.get(id) {
                    write.put(id.to_string(), person.to_json())?;
                }
            }
            write.commit()
        })();
        drop(people);
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not save who was remembered: status {status}"));
        }
        self.show();
    }

    fn load(&self) -> Result<(), Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let mut people = BTreeMap::new();
        for key in read.list_prefix("")? {
            let Some(id) = std::str::from_utf8(&key).ok().and_then(|id| id.parse::<u64>().ok()) else { continue };
            if let Some(person) = read.get(&key)?.and_then(|bytes| Person::from_json(&bytes)) {
                people.insert(id, person);
            }
        }
        *self.people.lock().unwrap_or_else(PoisonError::into_inner) = people;
        Ok(())
    }

    fn show(&self) {
        let people = self.people.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows = vec![
            Row::Section { title: "Remembered".into(), subtitle: String::new() },
            Row::Text {
                title: match people.len() {
                    0 => "Nobody yet".to_owned(),
                    1 => "1 person".to_owned(),
                    count => format!("{count} people"),
                },
                subtitle: String::new(),
            },
        ];
        let mut sorted: Vec<(&u64, &Person)> = people.iter().collect();
        sorted.sort_by_key(|(_, person)| person.name.to_lowercase());
        rows.extend(sorted.into_iter().take(SHOWN).map(|(&id, person)| person.row(id)));
        if people.len() > SHOWN {
            rows.push(Row::Text { title: format!("And {} more", people.len() - SHOWN), subtitle: String::new() });
        }
        drop(people);
        let _ = self.options.set_extra(rows);
    }
}

struct IRememberYou {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for IRememberYou {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            people: Mutex::new(BTreeMap::new()),
            changed: Mutex::new(Vec::new()),
            dirty: AtomicBool::new(false),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load()?;
        shared.options.publish("IRememberYou", "Keeps the names of everyone you talk with.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        let kinds = event_bit(EVENT_READY) | event_bit(EVENT_MESSAGE_CREATE);
        shared.host.events()?.subscribe(kinds, move |event| events.event(event))?;
        // New people are saved and shown within seconds.
        let saving = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(5), Duration::from_secs(5), move || {
            saving.save();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        self.timer = None;
        self.shared.save();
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
    type: IRememberYou,
    id: "protonncord.i-remember-you",
    name: "IRememberYou",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: &str, username: &str) -> Person {
        Person { name: name.into(), username: username.into(), via: "DM".into(), seen: "12:00, 5 Dec".into() }
    }

    #[test]
    fn people_are_kept_and_renamed_never_forgotten() {
        let mut people = BTreeMap::new();
        assert!(remember(&mut people, 40, person("Ann", "ann")));
        assert!(!remember(&mut people, 40, person("Ann", "ann")));
        // A new display name replaces the old; a missing username keeps it.
        assert!(remember(&mut people, 40, person("Annie", "")));
        assert_eq!((people[&40].name.as_str(), people[&40].username.as_str()), ("Annie", "ann"));
        assert!(!remember(&mut people, 40, person("Annie", "")));
        assert!(!remember(&mut people, 41, person("", "")));
        assert!(!remember(&mut people, 0, person("Zed", "zed")));
        assert_eq!(people.len(), 1);
    }

    #[test]
    fn a_person_round_trips_and_reads_as_a_row() {
        let ann = person("Ann", "ann1");
        assert_eq!(Person::from_json(ann.to_json().as_bytes()), Some(ann.clone()));
        let Row::Text { title, subtitle } = ann.row(40) else { panic!("not a text row") };
        assert_eq!(title, "Ann · @ann1");
        assert_eq!(subtitle, "DM · ID 40 · 12:00, 5 Dec");
    }
}
