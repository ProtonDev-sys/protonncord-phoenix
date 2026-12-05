//! RelationshipNotifier: Vencord's plugin of the same name for Phoenix.
//! Shows a notification when a friend, a friend request, a server or a
//! group DM is gone, and checks for those that went while Discord was
//! closed when it connects again.
//!
//! What the account has is kept in the plugin's storage and compared with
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
    Opt::section("Notify when", ""),
    Opt::switch("friends", "A friend is gone", "Removed you, or you them", true),
    Opt::switch("requests", "A friend request is gone", "One sent to you", true),
    Opt::switch("servers", "You are no longer in a server", "", true),
    Opt::switch("groups", "You are no longer in a group DM", "", true),
    Opt::switch("offline", "While Discord was closed", "Checked when it connects", true),
];

const NAMESPACE: &str = "known";
/// The most notices listed on the settings page.
const RECENT: usize = 30;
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

    fn is_empty(&self) -> bool {
        self.friends.is_empty() && self.servers.is_empty() && self.groups.is_empty()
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
    /// What the account had when last seen; `None` before the first time.
    known: Mutex<Option<Known>>,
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
            EVENT_READY => self.ready(),
            EVENT_RELATIONSHIP_REMOVE => {
                let gone = match value["type"].as_i64() {
                    Some(1) => Gone::Friend,
                    Some(3) => Gone::Request,
                    _ => return self.refresh(),
                };
                let name = self.name(event.user, event.text, gone);
                self.tell(gone, &name, false);
                self.refresh();
            }
            EVENT_GUILD_REMOVE => {
                if value["unavailable"].as_bool() == Some(true) {
                    return;
                }
                let name = self.name(event.guild, event.text, Gone::Server);
                self.tell(Gone::Server, &name, false);
                self.refresh();
            }
            EVENT_CHANNEL_DELETE if value["type"].as_i64() == Some(3) => {
                let name = self.name(event.channel, event.text, Gone::Group);
                self.tell(Gone::Group, &name, false);
                self.refresh();
            }
            EVENT_RELATIONSHIP_ADD => self.refresh(),
            _ => {}
        }
    }

    /// The name the event carries, or else the one kept.
    fn name(&self, id: u64, text: &str, gone: Gone) -> String {
        if !text.is_empty() {
            return text.to_owned();
        }
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = known.as_ref().and_then(|known| match gone {
            Gone::Friend => known.friends.get(&id),
            Gone::Request => known.requests.get(&id),
            Gone::Server => known.servers.get(&id),
            Gone::Group => known.groups.get(&id),
        });
        kept.cloned().unwrap_or_else(|| format!("ID {id}"))
    }

    /// Discord is ready: compares what was kept with what there is now.
    fn ready(&self) {
        let now = match self.now() {
            Ok(now) => now,
            Err(status) => return self.host.log(LogLevel::WARN, &format!("could not list the account's relationships: status {status}")),
        };
        self.host.log(
            LogLevel::INFO,
            &format!("knows {} friends, {} servers and {} group DMs", now.friends.len(), now.servers.len(), now.groups.len()),
        );
        let before = self.known.lock().unwrap_or_else(PoisonError::into_inner).clone();
        // An account that seems to have nothing at all was not read right.
        if let Some(before) = before.filter(|before| self.options.on("offline") && !(now.is_empty() && !before.is_empty())) {
            let gone: Vec<_> = before.gone(&now).into_iter().filter(|(gone, _)| self.options.on(gone.option())).collect();
            if !gone.is_empty() {
                self.host.log(LogLevel::INFO, &format!("found {} changes while Discord was closed", gone.len()));
            }
            if gone.len() > AT_ONCE {
                for (kind, name) in &gone {
                    self.remember(&kind.text(name));
                }
                self.show_notification("While Discord was closed", &format!("{} friends, servers or groups are gone. See RelationshipNotifier's page.", gone.len()));
            } else {
                for (kind, name) in gone {
                    self.tell(kind, &name, true);
                }
            }
        }
        self.keep(now);
    }

    /// Takes what there is now as known.
    fn refresh(&self) {
        if let Ok(now) = self.now() {
            self.keep(now);
        }
    }

    fn keep(&self, now: Known) {
        let saved = (|| {
            let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
            write.put("known", now.to_json())?;
            write.commit()
        })();
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not keep what the account has: status {status}"));
        }
        *self.known.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
        self.show();
    }

    fn tell(&self, gone: Gone, name: &str, offline: bool) {
        if !self.options.on(gone.option()) {
            return;
        }
        let text = gone.text(name);
        self.remember(&text);
        let title = if offline { format!("{} while Discord was closed", gone.title()) } else { gone.title().to_owned() };
        self.show_notification(&title, &text);
    }

    fn show_notification(&self, title: &str, body: &str) {
        if let Err(status) = self.events().and_then(|events| events.notify(title, body, "", 0)) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
    }

    fn remember(&self, text: &str) {
        let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        recent.push_back(format!("{} · {text}", local_time()));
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
            write.put("recent", text)?;
            write.commit()
        })();
    }

    fn load(&self) -> Result<(), Status> {
        let read = self.host.storage()?.begin_read(NAMESPACE)?;
        let known = read.get(b"known")?.and_then(|bytes| Known::from_json(&bytes));
        let recent: VecDeque<String> = read
            .get(b"recent")?
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .unwrap_or_default()
            .into();
        *self.known.lock().unwrap_or_else(PoisonError::into_inner) = known;
        *self.recent.lock().unwrap_or_else(PoisonError::into_inner) = recent;
        Ok(())
    }

    /// Lists what is watched and the newest notices under the options.
    fn show(&self) {
        let watched = match self.known.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            Some(known) => format!(
                "{} friends · {} servers · {} group DMs",
                known.friends.len(),
                known.servers.len(),
                known.groups.len()
            ),
            None => "Waiting for Discord to connect".to_owned(),
        };
        let mut rows = vec![
            Row::Section { title: "Watching".into(), subtitle: String::new() },
            Row::Text { title: watched, subtitle: String::new() },
            Row::Section { title: "Recent".into(), subtitle: String::new() },
        ];
        let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if recent.is_empty() {
            rows.push(Row::Text { title: "Nothing is gone yet".into(), subtitle: String::new() });
        }
        rows.extend(recent.iter().rev().map(|line| Row::Text { title: line.clone(), subtitle: String::new() }));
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
    fn what_is_known_round_trips() {
        let known = Known::from_lists(&[named(1, "Ann", 1)], &[named(20, "", 3)], &[named(10, "Tea Room", 0)]);
        assert_eq!(Known::from_json(known.to_json().as_bytes()), Some(known.clone()));
        assert_eq!(known.groups.get(&20).map(String::as_str), Some("Group 20"));
        assert_eq!(Gone::Server.text("Tea Room"), "You are no longer in Tea Room.");
    }
}
