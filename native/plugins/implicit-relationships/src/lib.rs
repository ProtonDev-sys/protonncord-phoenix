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
    sync::{Arc, Mutex, PoisonError},
};

const TITLE: &str = "ImplicitRelationships";
const DESCRIPTION: &str = "Lists the people you have a DM with who are not your friends.";
/// The most people the page lists; the rest are counted.
const MOST: usize = 50;

/// Someone listed: their name and username.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Person {
    name: String,
    username: String,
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
    /// What the page shows now, so it is published only when it changes.
    shown: Mutex<Option<Vec<Person>>>,
}

impl Shared {
    fn update(&self) -> Result<(), Status> {
        let events = self.host.events()?;
        let users = Named::parse_list(&events.list(NAMED_USER)?);
        let channels = Named::parse_list(&events.list(NAMED_CHANNEL)?);
        let people = implicit(&users, &channels, |user| events.lookup(NAMED_USER, user).ok().and_then(|found| Named::parse(&found)));
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        if shown.as_ref() == Some(&people) {
            return Ok(());
        }
        let count = people.len();
        let lines: Vec<(String, String)> =
            people.iter().take(MOST).map(|person| (person.name.clone(), person.username.clone())).collect();
        let heading = match count {
            0 => "No one: everyone you have a DM with is a friend".to_owned(),
            1 => "1 person".to_owned(),
            count => format!("{count} people"),
        };
        let more = (count > MOST).then(|| format!("and {} more", count - MOST));
        let mut items = vec![SettingsItem::Section { title: "Not your friends", subtitle: &heading }];
        items.extend(lines.iter().map(|(name, username)| SettingsItem::Text { title: name, subtitle: username }));
        if let Some(more) = &more {
            items.push(SettingsItem::Text { title: more, subtitle: "" });
        }
        self.host.settings()?.set_items(&items)?;
        self.host.log(LogLevel::INFO, &format!("listed {count} people who are not friends"));
        *shown = Some(people);
        Ok(())
    }
}

struct ImplicitRelationships {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Plugin for ImplicitRelationships {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, shown: Mutex::new(None) }), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let host = self.shared.host;
        let settings = host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text { title: "Waiting for Discord to connect", subtitle: "" }])?;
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
        // A DM that starts while Discord runs comes with no event of its
        // own, so the list is read again every minute.
        let shared = Arc::clone(&self.shared);
        let minute = std::time::Duration::from_secs(60);
        self.timer = Some(host.tasks()?.every(minute, minute, move || {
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
    fn someone_unknown_is_listed_by_id() {
        assert_eq!(implicit(&[], &[dm(11, 9)], |_| None), [Person { name: "User 9".into(), username: String::new() }]);
    }
}
