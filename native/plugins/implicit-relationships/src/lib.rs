//! ImplicitRelationships: lists, on its settings page, the people you have
//! a DM with who are not your friends, so they are easy to find again.
//! Equicord's plugin shows Discord's affinities in the Friends page; this
//! one reads the account's DMs and friends, which the host learns from
//! Discord's lists when it connects, and keeps the list up to date.

use protoncord_phoenix_api::{
    EVENT_CHANNEL_DELETE, EVENT_READY, EVENT_RELATIONSHIP_ADD, EVENT_RELATIONSHIP_REMOVE, Host, LogLevel, NAMED_CHANNEL,
    NAMED_USER, Plugin, SettingsItem, Status, TaskHandle, TimerAction, event_bit, export_plugin,
};
use protonncord_plugin_kit::Named;
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const TITLE: &str = "ImplicitRelationships";
const DESCRIPTION: &str = "Lists the people you have a DM with who are not your friends.";
const HEADING: &str = "Not your friends";
/// The most people the page lists; the rest are counted. A page has at most
/// 256 rows.
const MOST: usize = 240;
/// How often the lists are looked at again for a DM that started: that
/// comes with no event of its own.
const AGAIN: Duration = Duration::from_secs(300);

/// Someone listed: their name and username.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Person {
    name: String,
    username: String,
}

impl Person {
    /// `Ann · @ann1`, or the name alone where the username is the same.
    fn line(&self) -> String {
        if self.username.is_empty() || self.username == self.name { self.name.clone() } else { format!("{} · @{}", self.name, self.username) }
    }
}

/// The other people of the account's DMs who are not friends, have no
/// friend request and are not blocked, without bots, by name.
fn implicit(users: &[Named], channels: &[Named], lookup: impl Fn(u64) -> Option<Named>) -> Vec<Person> {
    let related: HashMap<u64, i64> = users.iter().map(|user| (user.id, user.kind)).collect();
    let mut found: Vec<Person> = channels
        .iter()
        .filter(|channel| channel.kind == 1)
        .filter_map(|channel| channel.recipients.first().copied())
        .filter(|user| related.get(user).is_none_or(|&kind| kind == 0))
        .filter_map(|user| {
            let known = lookup(user);
            if known.as_ref().is_some_and(|known| known.bot) {
                return None;
            }
            let name = known.as_ref().map(|known| known.shown("User")).unwrap_or_else(|| format!("User {user}"));
            let username = known.map(|known| known.username).unwrap_or_default();
            Some(Person { name, username })
        })
        .collect();
    found.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.username.cmp(&b.username)));
    found.dedup();
    found
}

struct Shared {
    host: Host,
    /// The lists the page was last made of, hashed: while they are the same
    /// so is the page.
    read: Mutex<Option<u64>>,
}

impl Shared {
    fn update(&self) -> Result<(), Status> {
        let events = self.host.events()?;
        let (users, channels) = (events.list(NAMED_USER)?, events.list(NAMED_CHANNEL)?);
        let mut hasher = DefaultHasher::new();
        (&users, &channels).hash(&mut hasher);
        let read = Some(hasher.finish());
        if *self.read.lock().unwrap_or_else(PoisonError::into_inner) == read {
            return Ok(());
        }
        let (users, channels) = (Named::parse_list(&users), Named::parse_list(&channels));
        let people = implicit(&users, &channels, |user| events.lookup(NAMED_USER, user).ok().and_then(|found| Named::parse(&found)));
        let mut lines = vec![match people.len() {
            0 => "Everyone you have a DM with is a friend".to_owned(),
            1 => "1 person".to_owned(),
            count => format!("{count} people"),
        }];
        lines.extend(people.iter().take(MOST).map(Person::line));
        if people.len() > MOST {
            lines.push(format!("And {} more", people.len() - MOST));
        }
        self.publish(&lines)?;
        self.host.log(LogLevel::INFO, &format!("listed {} people who are not friends", people.len()));
        *self.read.lock().unwrap_or_else(PoisonError::into_inner) = read;
        Ok(())
    }

    fn publish(&self, lines: &[String]) -> Result<(), Status> {
        let mut items = vec![SettingsItem::Section { title: HEADING, subtitle: "" }];
        items.extend(lines.iter().map(|line| SettingsItem::Text { title: line, subtitle: "" }));
        self.host.settings()?.set_items(&items)
    }
}

struct ImplicitRelationships {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for ImplicitRelationships {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, read: Mutex::new(None) }), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let host = self.shared.host;
        let settings = host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        self.shared.publish(&["Waiting for Discord to connect".to_owned()])?;
        let shared = Arc::clone(&self.shared);
        let kinds = event_bit(EVENT_READY)
            | event_bit(EVENT_RELATIONSHIP_ADD)
            | event_bit(EVENT_RELATIONSHIP_REMOVE)
            | event_bit(EVENT_CHANNEL_DELETE);
        host.events()?.subscribe(kinds, move |_| {
            if let Err(status) = shared.update() {
                shared.host.log(LogLevel::WARN, &format!("could not list who is not a friend: {status}"));
            }
        })?;
        let shared = Arc::clone(&self.shared);
        self.timer = Some(host.tasks()?.every(AGAIN, AGAIN, move || {
            let _ = shared.update();
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        Ok(())
    }
}

export_plugin! {
    type: ImplicitRelationships,
    id: "protonncord.implicit-relationships",
    name: "ImplicitRelationships",
    version: "0.1.0",
    capabilities: ["events", "settings", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(id: u64, name: &str, kind: i64) -> Named {
        Named { id, name: name.into(), kind, ..Named::default() }
    }

    fn dm(id: u64, with: u64) -> Named {
        Named { id, kind: 1, recipients: vec![with], ..Named::default() }
    }

    #[test]
    fn people_in_dms_who_are_not_friends_are_listed() {
        // 1 is a friend, 2 blocked, 3 has a request, 4 and 5 are not
        // related, 6 is a bot.
        let users = [named(1, "Ann", 1), named(2, "Bob", 2), named(3, "Cy", 3)];
        let mut group = dm(17, 4);
        group.kind = 3;
        let channels = [dm(11, 1), dm(12, 2), dm(13, 3), dm(14, 5), dm(15, 4), dm(16, 6), group];
        let lookup = |user: u64| -> Option<Named> {
            match user {
                4 => Some(Named { id: 4, name: "dee".into(), username: "dee_".into(), ..Named::default() }),
                5 => Some(Named { id: 5, name: "Ed".into(), username: "ed".into(), ..Named::default() }),
                6 => Some(Named { id: 6, name: "Robot".into(), bot: true, ..Named::default() }),
                _ => None,
            }
        };
        assert_eq!(
            implicit(&users, &channels, lookup),
            [
                Person { name: "dee".into(), username: "dee_".into() },
                Person { name: "Ed".into(), username: "ed".into() }
            ]
        );
    }

    #[test]
    fn a_username_is_said_where_it_is_not_the_name() {
        let line = |name: &str, username: &str| Person { name: name.into(), username: username.into() }.line();
        assert_eq!(line("Ed", "ed1"), "Ed · @ed1");
        assert_eq!(line("ed", "ed"), "ed");
        assert_eq!(line("User 9", ""), "User 9");
    }

    #[test]
    fn someone_unknown_is_listed_by_id() {
        assert_eq!(implicit(&[], &[dm(11, 9)], |_| None), [Person { name: "User 9".into(), username: String::new() }]);
    }
}
