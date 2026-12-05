//! UserMessagesPronouns: Vencord's plugin of the same name for Phoenix.
//! A message's author line shows the author's pronouns, from the last
//! profile Phoenix received for them, as Vencord reads Discord's profile
//! store: Phoenix loads a profile when it is opened.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, SettingsItem, Status, TimerAction, export_plugin};
use protonncord_plugin_kit::{
    authors::{Profiled, pronouns},
    header::{Decoration, headed},
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const NAME: &str = "UserMessagesPronouns";
const DESCRIPTION: &str = "Shows people's pronouns on their messages.";
/// How often authors without pronouns yet are asked about again.
const RECHECK: Duration = Duration::from_secs(3);

/// The tag for pronouns as the profile writes them.
fn tag(pronouns: &str) -> Option<String> {
    let pronouns = pronouns.split_whitespace().collect::<Vec<_>>().join(" ");
    (!pronouns.is_empty()).then_some(pronouns)
}

struct UserMessagesPronouns {
    host: Host,
}

impl Plugin for UserMessagesPronouns {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page(NAME, DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Pronouns",
            subtitle: "From the person's profile, once Phoenix has loaded it: it does when you open the profile",
        }])?;
        let host = self.host;
        let profiles = host.profiles()?;
        let seen = Arc::new(Profiled::new(pronouns));
        let logged = Mutex::new(HashSet::new());
        let decorating = Arc::clone(&seen);
        host.header()?.set(move |line| {
            let line = headed(line.json)?;
            let tag = tag(&decorating.get(profiles, line.message.author.id)??)?;
            if logged.lock().unwrap_or_else(PoisonError::into_inner).insert(line.message.author.id) {
                host.log(LogLevel::INFO, &format!("showed an author's pronouns \"{tag}\""));
            }
            Decoration::tag(tag).answer()
        })?;
        host.tasks()?
            .every(RECHECK, RECHECK, move || {
                if seen.recheck(profiles)
                    && let Ok(header) = host.header()
                {
                    let _ = header.refresh();
                }
                TimerAction::Continue
            })?
            .detach();
        Ok(())
    }
}

export_plugin! {
    type: UserMessagesPronouns,
    id: "protonncord.user-messages-pronouns",
    name: "UserMessagesPronouns",
    version: "0.1.0",
    capabilities: ["header", "profiles", "settings", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pronouns_are_one_line() {
        assert_eq!(tag(" they /\n them ").as_deref(), Some("they / them"));
        assert_eq!(tag("  "), None);
    }
}
