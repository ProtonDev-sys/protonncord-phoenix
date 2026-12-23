//! RelationshipNotifier: Vencord's plugin of the same name for Phoenix.
//! Shows a notification when a friend, a friend request, a server or a
//! group DM is gone, and checks for those that went while Discord was
//! closed when it connects again.
//!
//! What each account has is kept in the plugin's storage and compared with
//! what the host lists once Discord is ready. Phoenix does not say who
//! ended a friendship or left a server, so changes the user made show too.

use protoncord_phoenix_api::{
    EVENT_CHANNEL_DELETE, EVENT_GUILD_REMOVE, EVENT_READY, EVENT_RELATIONSHIP_ADD, EVENT_RELATIONSHIP_REMOVE, Event,
    Events, Host, LogLevel, NAMED_CHANNEL, NAMED_GUILD, NAMED_USER, PcStr, Plugin, Status, event_bit, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{Named, local_time};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const OPTIONS: &[Opt] = &[
    Opt::switch("friends", "Friends", "", true),
    Opt::switch("requests", "Friend requests", "", true),
    Opt::switch("servers", "Servers", "", true),
    Opt::switch("groups", "Group DMs", "", true),
    Opt::switch("offline", "Also while Discord was closed", "", true),
];

const NAMESPACE: &str = "known";
/// What an account has is under this and its ID; before two accounts were
/// told apart it was under this alone.
const KNOWN: &str = "known";
const RECENT_KEY: &str = "recent";
/// The most notices listed on the settings page.
const RECENT: usize = 30;
/// Between a notice's time and its text, as it is kept.
const PARTED: &str = " · ";
/// Past this many changes found at once, one notification sums them up.
const AT_ONCE: usize = 3;

/// What the account has, by kind: each ID with its name.
#[derive(Clone, Debug, Default, PartialEq)]
struct Known {
    friends: BTreeMap<u64, String>,
    requests: BTreeMap<u64, String>,
    servers: BTreeMap<u64, String>,
    groups: BTreeMap<u64, String>,
}

/// Something that is gone.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gone {
    Friend,
    Request,
    Server,
    Group,
}

impl Gone {
    fn option(self) -> &'static str {
        match self {
            Self::Friend => "friends",
            Self::Request => "requests",
            Self::Server => "servers",
            Self::Group => "groups",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Friend => "Friend removed",
            Self::Request => "Friend request removed",
            Self::Server => "Server left",
            Self::Group => "Group DM left",
        }
    }

    fn text(self, name: &str) -> String {
        match self {
            Self::Friend => format!("{name} is no longer your friend."),
            Self::Request => format!("The friend request from {name} is gone."),
            Self::Server => format!("You are no longer in {name}."),
            Self::Group => format!("You are no longer in the group {name}."),
        }
    }
}

impl Known {
    /// What the host lists now.
    fn from_lists(users: &[Named], channels: &[Named], guilds: &[Named]) -> Self {
        let by = |items: &mut dyn Iterator<Item = &Named>, what: &str| -> BTreeMap<u64, String> {
            items.map(|item| (item.id, item.shown(what))).collect()
        };
        Self {
            friends: by(&mut users.iter().filter(|user| user.kind == 1), "User"),
            requests: by(&mut users.iter().filter(|user| user.kind == 3), "User"),
            servers: by(&mut guilds.iter(), "Server"),
            groups: by(&mut channels.iter().filter(|channel| channel.kind == 3), "Group"),
        }
    }

    /// `now`, but with what this had of a kind of which nothing at all is
    /// listed any more: a list that could not be read, not a friend, server
    /// or group each gone at once.
    fn or_unread(&self, now: Known) -> Known {
        let read = |before: &BTreeMap<u64, String>, now: BTreeMap<u64, String>| {
            if now.is_empty() && before.len() > AT_ONCE { before.clone() } else { now }
        };
        Known {
            friends: read(&self.friends, now.friends),
            requests: read(&self.requests, now.requests),
            servers: read(&self.servers, now.servers),
            groups: read(&self.groups, now.groups),
        }
    }

    /// Whether this may be what the account that has `now` had: most of its
    /// friends and servers still are.
    fn is_of(&self, now: &Known) -> bool {
        let both = || self.friends.keys().map(|id| now.friends.contains_key(id)).chain(self.servers.keys().map(|id| now.servers.contains_key(id)));
        both().filter(|still| *still).count() * 2 > both().count()
    }

    /// What of this `id` is.
    fn kind_of(&self, id: u64) -> Option<Gone> {
        if self.friends.contains_key(&id) {
            Some(Gone::Friend)
        } else {
            self.requests.contains_key(&id).then_some(Gone::Request)
        }
    }

    /// What this had that `now` does not, with the names this knew.
    fn gone(&self, now: &Known) -> Vec<(Gone, String)> {
        let missing = |before: &BTreeMap<u64, String>, after: &[&BTreeMap<u64, String>], gone: Gone| {
            before
                .iter()
                .filter(|(id, _)| !after.iter().any(|after| after.contains_key(id)))
                .map(|(_, name)| (gone, name.clone()))
                .collect::<Vec<_>>()
        };
        let mut gone = missing(&self.friends, &[&now.friends], Gone::Friend);
        // A request that became a friendship is not gone.
        gone.extend(missing(&self.requests, &[&now.requests, &now.friends], Gone::Request));
        gone.extend(missing(&self.servers, &[&now.servers], Gone::Server));
        gone.extend(missing(&self.groups, &[&now.groups], Gone::Group));
        gone
    }

    fn to_json(&self) -> String {
        let map = |items: &BTreeMap<u64, String>| items.iter().map(|(id, name)| (id.to_string(), json!(name))).collect::<serde_json::Map<_, _>>();
        json!({"friends": map(&self.friends), "requests": map(&self.requests), "servers": map(&self.servers), "groups": map(&self.groups)})
            .to_string()
    }

    fn from_json(bytes: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let map = |field: &str| -> BTreeMap<u64, String> {
            value[field]
                .as_object()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|(id, name)| Some((id.parse().ok()?, name.as_str().unwrap_or_default().to_owned())))
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self { friends: map("friends"), requests: map("requests"), servers: map("servers"), groups: map("groups") })
    }
}

struct Shared {
    host: Host,
    options: Options,
    /// The account whose lists the host has, and what it had when last
    /// seen; `None` until Discord is ready.
    known: Mutex<Option<(u64, Known)>>,
    /// The notices shown, newest last.
    recent: Mutex<VecDeque<String>>,
}

impl Shared {
    fn events(&self) -> Result<Events, Status> {
        self.host.events()
    }

    /// What the host lists now.
    fn now(&self) -> Result<Known, Status> {
        let events = self.events()?;
        let users = Named::parse_list(&events.list(NAMED_USER)?);
        let channels = Named::parse_list(&events.list(NAMED_CHANNEL)?);
        let guilds = Named::parse_list(&events.list(NAMED_GUILD)?);
        Ok(Known::from_lists(&users, &channels, &guilds))
    }

    fn event(&self, event: &Event<'_>) {
        let value: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        match event.kind {
            EVENT_READY => self.ready(event.account),
            EVENT_RELATIONSHIP_REMOVE => {
                let gone = match value["type"].as_i64() {
                    Some(1) => Some(Gone::Friend),
                    Some(3) => Some(Gone::Request),
                    // A block, or a request of the account's own.
                    Some(_) => None,
                    None => self.with_known(event.account, |known| known.kind_of(event.user)).flatten(),
                };
                if let Some(gone) = gone {
                    self.tell(gone, &self.name(event, event.user, gone), false);
                }
                self.refresh(event.account);
            }
            EVENT_GUILD_REMOVE => {
                if value["unavailable"].as_bool() == Some(true) {
                    return;
                }
                self.tell(Gone::Server, &self.name(event, event.guild, Gone::Server), false);
                self.refresh(event.account);
            }
            EVENT_CHANNEL_DELETE if value["type"].as_i64() == Some(3) => {
                self.tell(Gone::Group, &self.name(event, event.channel, Gone::Group), false);
                self.refresh(event.account);
            }
            EVENT_RELATIONSHIP_ADD => self.refresh(event.account),
            _ => {}
        }
    }

    /// `read` of what is known, if it is of `account`.
    fn with_known<T>(&self, account: u64, read: impl FnOnce(&Known) -> T) -> Option<T> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.as_ref().filter(|(of, _)| *of == account).map(|(_, known)| read(known))
    }

    /// The name the event carries, or else the one kept.
    fn name(&self, event: &Event<'_>, id: u64, gone: Gone) -> String {
        if !event.text.is_empty() {
            return event.text.to_owned();
        }
        let kept = self.with_known(event.account, |known| {
            let of = match gone {
                Gone::Friend => &known.friends,
                Gone::Request => &known.requests,
                Gone::Server => &known.servers,
                Gone::Group => &known.groups,
            };
            of.get(&id).cloned()
        });
        kept.flatten().unwrap_or_else(|| format!("ID {id}"))
    }

    /// Discord is ready: compares what was kept with what there is now.
    fn ready(&self, account: u64) {
        let now = match self.now() {
            Ok(now) => now,
            Err(status) => return self.host.log(LogLevel::WARN, &format!("could not list the account's relationships: status {status}")),
        };
        self.host.log(
            LogLevel::INFO,
            &format!("knows {} friends, {} servers and {} group DMs", now.friends.len(), now.servers.len(), now.groups.len()),
        );
        let before = match self.kept(account, &now) {
            Ok(before) => before,
            Err(status) => {
                self.host.log(LogLevel::WARN, &format!("could not read what the account had: status {status}"));
                None
            }
        };
        let Some(before) = before else { return self.keep(account, now) };
        let now = before.or_unread(now);
        let gone: Vec<_> = before.gone(&now).into_iter().filter(|(gone, _)| self.options.on(gone.option())).collect();
        if self.options.on("offline") && !gone.is_empty() {
            self.host.log(LogLevel::INFO, &format!("found {} changes while Discord was closed", gone.len()));
            if gone.len() > AT_ONCE {
                self.remember(gone.iter().map(|(kind, name)| kind.text(name)).collect());
                self.show_notification("While Discord was closed", &format!("{} friends, servers or groups are gone. See RelationshipNotifier's page.", gone.len()));
            } else {
                for (kind, name) in gone {
                    self.tell(kind, &name, true);
                }
            }
        }
        self.keep(account, now);
    }

    /// What `account` had when last seen. What was kept before accounts were
    /// told apart is its own if most of it still is.
    fn kept(&self, account: u64, now: &Known) -> Result<Option<Known>, Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let of = |key: &str| Ok::<_, Status>(read.get(key)?.and_then(|bytes| Known::from_json(&bytes)));
        match of(&format!("{KNOWN}.{account}"))? {
            Some(known) => Ok(Some(known)),
            None => Ok(of(KNOWN)?.filter(|known| known.is_of(now))),
        }
    }

    /// Takes what there is now as known, if the host's lists are of
    /// `account`: they are of one of the accounts signed in.
    fn refresh(&self, account: u64) {
        if let Some(before) = self.with_known(account, Known::clone)
            && let Ok(now) = self.now()
        {
            let now = before.or_unread(now);
            if now != before {
                self.keep(account, now);
            }
        }
    }

    fn keep(&self, account: u64, now: Known) {
        let saved = (|| {
            let storage = self.host.storage()?;
            let old = storage.begin_read(NAMESPACE)?.get(KNOWN)?.and_then(|bytes| Known::from_json(&bytes));
            let mut write = storage.begin_write(NAMESPACE)?;
            write.put(format!("{KNOWN}.{account}"), now.to_json())?;
            if old.is_some_and(|old| old.is_of(&now)) {
                write.delete(KNOWN)?;
            }
            write.commit()
        })();
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not keep what the account has: status {status}"));
        }
        *self.known.lock().unwrap_or_else(PoisonError::into_inner) = Some((account, now));
        self.show();
    }

    fn tell(&self, gone: Gone, name: &str, offline: bool) {
        if !self.options.on(gone.option()) {
            return;
        }
        let text = gone.text(name);
        self.remember(vec![text.clone()]);
        let title = if offline { format!("{} while Discord was closed", gone.title()) } else { gone.title().to_owned() };
        self.show_notification(&title, &text);
    }

    fn show_notification(&self, title: &str, body: &str) {
        if let Err(status) = self.events().and_then(|events| events.notify(title, body, "", 0)) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
    }

    fn remember(&self, texts: Vec<String>) {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.extend(texts.into_iter().map(|text| format!("{}{PARTED}{text}", local_time())));
        while recent.len() > RECENT {
            recent.pop_front();
        }
        drop(recent);
        self.save_recent();
        self.show();
    }

    fn save_recent(&self) {
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let text = Value::Array(recent.iter().map(|line| json!(line)).collect()).to_string();
        drop(recent);
        let _ = (|| {
            let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
            write.put(RECENT_KEY, text)?;
            write.commit()
        })();
    }

    fn load(&self) -> Result<(), Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let recent: VecDeque<String> = read
            .get(RECENT_KEY)?
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .unwrap_or_default()
            .into();
        *self.recent.lock().unwrap_or_else(PoisonError::into_inner) = recent;
        Ok(())
    }

    /// Lists the newest notices under the options, or what is watched
    /// while there are none.
    fn show(&self) {
        let watched = match self.known.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            Some((_, known)) => format!(
                "{} friends · {} servers · {} group DMs",
                known.friends.len(),
                known.servers.len(),
                known.groups.len()
            ),
            None => "Waiting for Discord to connect".to_owned(),
        };
        let mut rows = vec![Row::Section { title: "Recent".into(), subtitle: String::new() }];
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if recent.is_empty() {
            rows.push(Row::Text { title: "Nothing is gone yet".into(), subtitle: watched });
        }
        rows.extend(recent.iter().rev().map(|line| {
            let (time, text) = line.split_once(PARTED).unwrap_or(("", line));
            Row::Text { title: text.to_owned(), subtitle: time.to_owned() }
        }));
        drop(recent);
        let _ = self.options.set_extra(rows);
    }
}

struct RelationshipNotifier {
    shared: Arc<Shared>,
}

impl Plugin for RelationshipNotifier {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            known: Mutex::new(None),
            recent: Mutex::new(VecDeque::new()),
        };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load()?;
        shared.options.publish("RelationshipNotifier", "Tells you when a friend, server or group DM is gone.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        let kinds = event_bit(EVENT_READY)
            | event_bit(EVENT_RELATIONSHIP_ADD)
            | event_bit(EVENT_RELATIONSHIP_REMOVE)
            | event_bit(EVENT_GUILD_REMOVE)
            | event_bit(EVENT_CHANNEL_DELETE);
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
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: RelationshipNotifier,
    id: "protonncord.relationship-notifier",
    name: "RelationshipNotifier",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(id: u64, name: &str, kind: i64) -> Named {
        Named { id, name: name.into(), kind, ..Named::default() }
    }

    #[test]
    fn what_went_while_closed_is_found() {
        let before = Known::from_lists(
            &[named(1, "Ann", 1), named(2, "Bob", 1), named(3, "Cy", 3), named(4, "Di", 3), named(5, "Ed", 2)],
            &[named(20, "Club", 3), named(21, "", 1)],
            &[named(10, "Tea Room", 0), named(11, "Old", 0)],
        );
        // Bob is gone, Cy's request became a friendship, Di's request is
        // gone, the Old server and the Club group are gone.
        let now = Known::from_lists(&[named(1, "Ann", 1), named(3, "Cy", 1)], &[named(21, "", 1)], &[named(10, "Tea Room", 0)]);
        assert_eq!(
            before.gone(&now),
            [(Gone::Friend, "Bob".into()), (Gone::Request, "Di".into()), (Gone::Server, "Old".into()), (Gone::Group, "Club".into())]
        );
        assert!(now.gone(&now).is_empty());
        // Blocked users and DMs are not watched.
        assert!(!before.friends.contains_key(&5) && !before.groups.contains_key(&21));
    }

    #[test]
    fn a_list_that_could_not_be_read_is_not_all_gone() {
        let friends: Vec<Named> = (1..=5).map(|id| named(id, "Ann", 1)).collect();
        let before = Known::from_lists(&friends, &[], &[named(10, "Tea Room", 0)]);
        let now = before.or_unread(Known::from_lists(&[], &[], &[]));
        assert_eq!(now.friends, before.friends);
        // One server of one may well be gone.
        assert_eq!(before.gone(&now), [(Gone::Server, "Tea Room".into())]);
    }

    #[test]
    fn what_was_kept_for_nobody_goes_to_the_account_it_is_of() {
        let kept = Known::from_lists(&[named(1, "Ann", 1), named(2, "Bob", 1)], &[], &[named(10, "Tea Room", 0)]);
        let own = Known::from_lists(&[named(1, "Ann", 1)], &[], &[named(10, "Tea Room", 0), named(11, "New", 0)]);
        let other = Known::from_lists(&[named(7, "Gil", 1), named(1, "Ann", 1)], &[], &[]);
        assert!(kept.is_of(&own));
        assert!(!kept.is_of(&other));
        assert!(!Known::default().is_of(&own));
        assert_eq!((kept.kind_of(2), kept.kind_of(10)), (Some(Gone::Friend), None));
    }

    #[test]
    fn what_is_known_round_trips() {
        let known = Known::from_lists(&[named(1, "Ann", 1)], &[named(20, "", 3)], &[named(10, "Tea Room", 0)]);
        assert_eq!(Known::from_json(known.to_json().as_bytes()), Some(known.clone()));
        assert_eq!(known.groups.get(&20).map(String::as_str), Some("Group 20"));
        assert_eq!(Gone::Server.text("Tea Room"), "You are no longer in Tea Room.");
    }
}
