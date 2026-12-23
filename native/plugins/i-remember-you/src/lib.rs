//! IRememberYou: Equicord's plugin of the same name for Phoenix. Keeps
//! everyone you talk with in DMs and group DMs, and your friends, in the
//! plugin's storage, so their names and IDs are still there if a friend,
//! a DM or the account itself is lost. The page finds them by name or ID.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, EVENT_READY, Event, Host, LogLevel, NAMED_CHANNEL, NAMED_USER, PcStr, Plugin, Status,
    event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{Named, local_time, soon::Soon, user_name};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

const OPTIONS: &[Opt] = &[Opt::switch("bots", "Bots too", "", false)];

const NAMESPACE: &str = "people";
/// The most people listed on the settings page at once: a page has at most
/// 256 rows.
const SHOWN: usize = 200;
/// How long after somebody new they are saved, with those who came after.
const DELAY: Duration = Duration::from_secs(5);
/// The search bar's ID.
const FIND: &str = "find";

/// Someone remembered.
#[derive(Clone, Debug, Default, PartialEq)]
struct Person {
    name: String,
    username: String,
    /// "Friend", "DM" or a group's name.
    via: String,
    /// When they were first seen under this name, as the local clock showed
    /// it.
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
        Row::Text { title: format!("{}{username}", self.name), subtitle: format!("{} · ID {id}", self.via) }
    }

    /// Whether a search for `wanted`, in small letters, finds them.
    fn is_found(&self, id: u64, wanted: &str) -> bool {
        wanted.is_empty()
            || self.name.to_lowercase().contains(wanted)
            || self.username.to_lowercase().contains(wanted.trim_start_matches('@'))
            || id.to_string().contains(wanted)
    }
}

/// The search bar, and under it how many people it finds and those, by
/// name.
fn listed(people: &BTreeMap<u64, Person>, query: &str) -> Vec<Row> {
    let wanted = query.trim().to_lowercase();
    let mut found: Vec<(&u64, &Person)> = people.iter().filter(|(id, person)| person.is_found(**id, &wanted)).collect();
    found.sort_by_key(|(_, person)| person.name.to_lowercase());
    let text = |title: String| Row::Text { title, subtitle: String::new() };
    let mut rows = vec![
        Row::Section { title: "Remembered".into(), subtitle: String::new() },
        Row::Field {
            id: FIND.into(),
            title: String::new(),
            subtitle: String::new(),
            value: query.to_owned(),
            hint: "Search by name or ID".into(),
            search: true,
        },
        text(match found.len() {
            0 if people.is_empty() => "Nobody yet".to_owned(),
            0 => "Nobody by that name".to_owned(),
            1 => "1 person".to_owned(),
            count => format!("{count} people"),
        }),
    ];
    let more = found.len().saturating_sub(SHOWN);
    rows.extend(found.into_iter().take(SHOWN).map(|(&id, person)| person.row(id)));
    if more > 0 {
        rows.push(text(format!("And {more} more")));
    }
    rows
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
    saving: Soon,
    /// What the search bar has.
    query: Mutex<String>,
}

impl Shared {
    fn people(&self) -> MutexGuard<'_, BTreeMap<u64, Person>> {
        self.people.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn event(self: &Arc<Self>, event: &Event<'_>) {
        match event.kind {
            EVENT_READY => self.ready(),
            EVENT_MESSAGE_CREATE if event.guild == 0 && event.user != event.account => {
                let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
                if message["author"]["bot"].as_bool() == Some(true) && !self.options.on("bots") {
                    return;
                }
                let Some(name) = user_name(&message["author"]) else { return };
                let username = message["author"]["username"].as_str().unwrap_or_default().to_owned();
                if self.take(event.user, Person { name: name.to_owned(), username, via: "DM".into(), seen: local_time() }) {
                    let shared = Arc::clone(self);
                    self.saving.ask(move || shared.save());
                }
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
        for user in users.iter().filter(|user| user.kind == 1) {
            self.take(user.id, person(user, "Friend"));
        }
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
        let count = self.people().len();
        self.host.log(LogLevel::INFO, &format!("remembers {count} people"));
        self.save();
    }

    /// Remembers a person. Returns whether that was anything new.
    fn take(&self, id: u64, person: Person) -> bool {
        let new = remember(&mut self.people(), id, person);
        if new {
            self.changed.lock().unwrap_or_else(PoisonError::into_inner).push(id);
        }
        new
    }

    /// Saves who changed, and shows them.
    fn save(&self) {
        let changed = std::mem::take(&mut *self.changed.lock().unwrap_or_else(PoisonError::into_inner));
        if changed.is_empty() {
            return;
        }
        let records: Vec<(u64, String)> = {
            let people = self.people();
            changed.iter().filter_map(|id| Some((*id, people.get(id)?.to_json()))).collect()
        };
        let saved = (|| {
            let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
            for (id, record) in &records {
                write.put(id.to_string(), record)?;
            }
            write.commit()
        })();
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not save who was remembered: status {status}"));
            // They are saved with whoever changes next.
            self.changed.lock().unwrap_or_else(PoisonError::into_inner).extend(changed);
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
        *self.people() = people;
        Ok(())
    }

    fn show(&self) {
        let query = self.query.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let rows = listed(&self.people(), &query);
        let _ = self.options.set_extra(rows);
    }

    fn setting(&self, id: &str, value: u8) {
        if id != FIND {
            let _ = self.options.handle(id, value);
            return;
        }
        let typed = self.options.settings().input_text(FIND, 0).unwrap_or_default();
        *self.query.lock().unwrap_or_else(PoisonError::into_inner) = typed.chars().filter(|letter| !letter.is_control()).take(80).collect();
        self.show();
    }
}

struct IRememberYou {
    shared: Arc<Shared>,
}

impl Plugin for IRememberYou {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            people: Mutex::new(BTreeMap::new()),
            changed: Mutex::new(Vec::new()),
            saving: Soon::new(host, DELAY),
            query: Mutex::default(),
        };
        Ok(Self { shared: Arc::new(shared) })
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
        shared.host.events()?.subscribe(kinds, move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        self.shared.save();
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
        assert_eq!(subtitle, "DM · ID 40");
    }

    #[test]
    fn a_search_finds_by_name_username_and_id() {
        let people = BTreeMap::from([(140, person("Bo", "bo1")), (250, person("Ann", "ann1")), (260, person("Cy", "cyann"))]);
        let found = |query: &str| {
            let titles = |row: Row| if let Row::Text { title, .. } = row { Some(title) } else { None };
            listed(&people, query).into_iter().filter_map(titles).collect::<Vec<_>>()
        };
        assert_eq!(found(""), ["3 people", "Ann · @ann1", "Bo · @bo1", "Cy · @cyann"]);
        assert_eq!(found("ANN "), ["2 people", "Ann · @ann1", "Cy · @cyann"]);
        assert_eq!(found("@bo1"), ["1 person", "Bo · @bo1"]);
        assert_eq!(found("250"), ["1 person", "Ann · @ann1"]);
        assert_eq!(found("zed"), ["Nobody by that name"]);
        let many: BTreeMap<u64, Person> = (1..=300).map(|id| (id, person("Ann", "ann"))).collect();
        assert!(listed(&many, "").len() <= 250);
        let Some(Row::Text { title, .. }) = listed(&many, "").pop() else { panic!("not a text row") };
        assert_eq!(title, "And 100 more");
    }
}
