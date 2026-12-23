//! MutualGroupDMs: a profile shows, under the bio, the group DMs the
//! account shares with that person. The group DMs come from the account's
//! lists, which the host reads when Discord connects and keeps up to date:
//! they are read again for each profile, which are seldom opened.

use protoncord_phoenix_api::{EVENT_READY, Host, LogLevel, NAMED_CHANNEL, Plugin, Status, event_bit, export_plugin};
use protonncord_plugin_kit::{Named, plain};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};

/// The most group names a line lists; the rest are counted.
const MOST: usize = 5;
/// The most characters of a name, and of all of them: the host takes a line
/// of 300.
const MOST_NAME: usize = 40;
const MOST_NAMES: usize = 240;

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
    let mut length = 0;
    // The first fits, however it is written.
    let names: Vec<String> = names
        .iter()
        .take(MOST)
        .map(|name| plain(name, MOST_NAME))
        .take_while(|name| {
            length += name.chars().count() + 2;
            length <= MOST_NAMES
        })
        .collect();
    let mut shown = names.join(", ");
    if count > names.len() {
        shown.push_str(&format!(" and {} more", count - names.len()));
    }
    let what = if count == 1 { "group DM" } else { "group DMs" };
    Some(format!("**{count} mutual {what}:** {shown}"))
}

/// The account's group DMs, counted in the log the first time.
fn groups(host: Host, counted: &AtomicBool) -> Vec<Named> {
    let list = host.events().and_then(|events| events.list(NAMED_CHANNEL)).unwrap_or_default();
    let found: Vec<Named> = Named::parse_list(&list).into_iter().filter(|channel| channel.kind == 3).collect();
    if !found.is_empty() && !counted.swap(true, Relaxed) {
        host.log(LogLevel::INFO, &format!("the account is in {} group DMs", found.len()));
    }
    found
}

struct MutualGroupDms {
    host: Host,
}

impl Plugin for MutualGroupDms {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let host = self.host;
        let settings = host.settings()?;
        settings.publish_page("MutualGroupDMs", "Shows the group DMs you share with someone on their profile.")?;
        let counted = Arc::new(AtomicBool::new(false));
        let counting = Arc::clone(&counted);
        // Tells once the lists are read; the host keeps them from here on.
        host.events()?.subscribe(event_bit(EVENT_READY), move |_| {
            groups(host, &counting);
        })?;
        host.profiles()?.set(move |profile| {
            let line = line(&groups(host, &counted), profile.user)?;
            host.log(LogLevel::INFO, "showed mutual group DMs on a profile");
            Some(json!({"lines": [line]}).to_string())
        })
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.host.events() {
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
    fn a_line_is_one_the_host_takes() {
        assert_eq!(line(&[group(1, "**[x](y)**", &[5])], 5).as_deref(), Some("**1 mutual group DM:** \\*\\*\\[x\\]\\(y\\)\\*\\*"));
        let groups: Vec<Named> = (0..9).map(|index| group(index, &format!("{index}{}", "*".repeat(90)), &[5])).collect();
        let line = line(&groups, 5).unwrap();
        assert!(line.chars().count() <= 300 && line.ends_with(" more"), "{line}");
    }

    #[test]
    fn a_long_list_is_cut() {
        let groups: Vec<Named> = (0..7).map(|index| group(index, &format!("g{index}"), &[5])).collect();
        assert_eq!(line(&groups, 5).as_deref(), Some("**7 mutual group DMs:** g0, g1, g2, g3, g4 and 2 more"));
    }
}
