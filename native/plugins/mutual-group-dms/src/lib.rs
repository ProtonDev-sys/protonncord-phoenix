//! MutualGroupDMs: a profile shows, under the bio, the group DMs the
//! account shares with that person. The group DMs come from the account's
//! lists, which the host reads when Discord connects and keeps up to date.

use protoncord_phoenix_api::{
    EVENT_CHANNEL_DELETE, EVENT_CHANNEL_RECIPIENT_ADD, EVENT_CHANNEL_RECIPIENT_REMOVE, EVENT_READY, Host, LogLevel,
    NAMED_CHANNEL, Plugin, SettingsItem, Status, event_bit, export_plugin,
};
use protonncord_plugin_kit::Named;
use serde_json::json;
use std::sync::{Arc, Mutex, PoisonError};

/// The most group names a line lists; the rest are counted.
const MOST: usize = 5;

/// The line under the bio for `user`, given the account's group DMs, or
/// `None` when they share none.
fn line(groups: &[Named], user: u64) -> Option<String> {
    let mut names: Vec<String> =
        groups.iter().filter(|group| group.kind == 3 && group.recipients.contains(&user)).map(|group| group.shown("Group")).collect();
    if names.is_empty() {
        return None;
    }
    names.sort_by_key(|name| name.to_lowercase());
    let count = names.len();
    let mut shown = names.into_iter().take(MOST).collect::<Vec<_>>().join(", ");
    if count > MOST {
        shown.push_str(&format!(" and {} more", count - MOST));
    }
    let what = if count == 1 { "group DM" } else { "group DMs" };
    Some(format!("**{count} mutual {what}:** {shown}"))
}

struct Shared {
    host: Host,
    /// The account's group DMs, read again when they change.
    groups: Mutex<Option<Vec<Named>>>,
}

impl Shared {
    fn groups(&self) -> Vec<Named> {
        let mut groups = self.groups.lock().unwrap_or_else(PoisonError::into_inner);
        if groups.is_none()
            && let Ok(list) = self.host.events().and_then(|events| events.list(NAMED_CHANNEL))
        {
            let found: Vec<Named> = Named::parse_list(&list).into_iter().filter(|channel| channel.kind == 3).collect();
            self.host.log(LogLevel::INFO, &format!("the account is in {} group DMs", found.len()));
            *groups = Some(found);
        }
        groups.clone().unwrap_or_default()
    }
}

struct MutualGroupDms {
    shared: Arc<Shared>,
}

impl Plugin for MutualGroupDms {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, groups: Mutex::new(None) }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let host = self.shared.host;
        let settings = host.settings()?;
        settings.publish_page("MutualGroupDMs", "Shows the group DMs you share with someone on their profile.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Mutual group DMs",
            subtitle: "Under the bio of a profile you open, when you share any",
        }])?;
        let shared = Arc::clone(&self.shared);
        let kinds = event_bit(EVENT_READY)
            | event_bit(EVENT_CHANNEL_RECIPIENT_ADD)
            | event_bit(EVENT_CHANNEL_RECIPIENT_REMOVE)
            | event_bit(EVENT_CHANNEL_DELETE);
        // Read again on the next profile, and once the lists are complete.
        host.events()?.subscribe(kinds, move |event| {
            *shared.groups.lock().unwrap_or_else(PoisonError::into_inner) = None;
            if event.kind == EVENT_READY {
                shared.groups();
            }
        })?;
        let shared = Arc::clone(&self.shared);
        host.profiles()?.set(move |profile| {
            let line = line(&shared.groups(), profile.user)?;
            shared.host.log(LogLevel::INFO, "showed mutual group DMs on a profile");
            Some(json!({"lines": [line]}).to_string())
        })
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
        Ok(())
    }
}

export_plugin! {
    type: MutualGroupDms,
    id: "protonncord.mutual-group-dms",
    name: "MutualGroupDMs",
    version: "0.1.0",
    capabilities: ["events", "profiles", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(id: u64, name: &str, recipients: &[u64]) -> Named {
        Named { id, name: name.into(), kind: 3, recipients: recipients.to_vec(), ..Named::default() }
    }

    #[test]
    fn a_profile_lists_the_groups_shared_with_them() {
        let groups = [group(1, "Tea", &[5, 6]), group(2, "", &[5]), group(3, "Other", &[6]), group(4, "art", &[5])];
        assert_eq!(line(&groups, 5).as_deref(), Some("**3 mutual group DMs:** art, Group 2, Tea"));
        assert_eq!(line(&groups, 6).as_deref(), Some("**2 mutual group DMs:** Other, Tea"));
        assert_eq!(line(&groups, 7), None);
        assert_eq!(line(&[group(1, "Tea", &[5])], 5).as_deref(), Some("**1 mutual group DM:** Tea"));
    }

    #[test]
    fn a_long_list_is_cut() {
        let groups: Vec<Named> = (0..7).map(|index| group(index, &format!("g{index}"), &[5])).collect();
        assert_eq!(line(&groups, 5).as_deref(), Some("**7 mutual group DMs:** g0, g1, g2, g3, g4 and 2 more"));
    }
}
