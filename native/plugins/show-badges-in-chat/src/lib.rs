//! ShowBadgesInChat: Equicord's plugin of the same name for Phoenix. A
//! message's author line shows the author's profile badges, from the last
//! profile Phoenix received for them, as Equicord reads Discord's profile
//! store. Phoenix loads a profile when it is opened.
//!
//! Tags are text, so each badge is a short name rather than its icon.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, TimerAction, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    authors::{Badge, Profiled, badges},
    header::{Decoration, headed},
};
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const NAME: &str = "ShowBadgesInChat";
const DESCRIPTION: &str = "Shows people's profile badges on their messages.";
/// How often authors without a profile yet are asked about again.
const RECHECK: Duration = Duration::from_secs(3);
/// The most badges one author line shows.
const MOST: usize = 3;

const OPTIONS: &[Opt] = &[
    Opt::section("Badges", "From the person's profile, once Phoenix has loaded it: it does when you open the profile"),
    Opt::switch("nitro", "Nitro", "Nitro subscriptions", true),
    Opt::switch("boosting", "Server boosting", "Boosting a server", true),
    Opt::switch("other", "Other badges", "HypeSquad, Active Developer, Early Supporter and the rest", true),
];

/// Which option shows a badge.
fn kind(id: &str) -> &'static str {
    if id == "premium" || id.starts_with("premium_tenure") {
        "nitro"
    } else if id.starts_with("guild_booster") {
        "boosting"
    } else {
        "other"
    }
}

/// A short name for a badge, or `None` for one with neither a known name
/// nor a short description.
fn short_name(badge: &Badge) -> Option<String> {
    let known = match badge.id.as_str() {
        "staff" => "Staff",
        "partner" => "Partner",
        "certified_moderator" => "Mod Alumni",
        "hypesquad" => "HypeSquad Events",
        "hypesquad_house_1" => "Bravery",
        "hypesquad_house_2" => "Brilliance",
        "hypesquad_house_3" => "Balance",
        "bug_hunter_level_1" | "bug_hunter_level_2" => "Bug Hunter",
        "verified_developer" => "Early Developer",
        "early_supporter" => "Early Supporter",
        "active_developer" => "Active Developer",
        "legacy_username" => "Legacy Name",
        "quest_completed" => "Quest",
        "bot_commands" => "Commands",
        "automod" => "AutoMod",
        "orb_profile_badge" => "Orbs",
        id if kind(id) == "nitro" => "Nitro",
        id if kind(id) == "boosting" => "Booster",
        _ => {
            let description = badge.description.trim();
            return (!description.is_empty() && description.len() <= 24).then(|| description.to_owned());
        }
    };
    Some(known.to_owned())
}

/// The tags for a profile's badges, those whose option is on, each name
/// once.
fn tags(badges: &[Badge], shown: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for badge in badges.iter().filter(|badge| shown(kind(&badge.id))) {
        if let Some(name) = short_name(badge)
            && !tags.contains(&name)
        {
            tags.push(name);
        }
    }
    tags.truncate(MOST);
    tags
}

struct ShowBadgesInChat {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for ShowBadgesInChat {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(NAME, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let host = self.host;
        let profiles = host.profiles()?;
        let seen = Arc::new(Profiled::new(badges));
        let options = Arc::clone(&self.options);
        let logged = Mutex::new(HashSet::new());
        let decorating = Arc::clone(&seen);
        host.header()?.set(move |line| {
            let line = headed(line.json)?;
            let badges = decorating.get(profiles, line.message.author.id)?;
            let tags = tags(&badges, &|kind| options.on(kind));
            if tags.is_empty() {
                return None;
            }
            if logged.lock().unwrap_or_else(PoisonError::into_inner).insert(line.message.author.id) {
                host.log(LogLevel::INFO, &format!("showed an author's badges \"{}\"", tags.join("\", \"")));
            }
            Decoration { tags, ..Decoration::default() }.answer()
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

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ShowBadgesInChat>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(header) = plugin.host.header()
        {
            let _ = header.refresh();
        }
    });
}

export_plugin! {
    type: ShowBadgesInChat,
    id: "protonncord.show-badges-in-chat",
    name: "ShowBadgesInChat",
    version: "0.1.0",
    capabilities: ["header", "profiles", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn badge(id: &str, description: &str) -> Badge {
        Badge { id: id.into(), description: description.into() }
    }

    #[test]
    fn badges_get_short_names_once() {
        let badges = [
            badge("premium", "Subscriber since 1 Jan 2020"),
            badge("premium_tenure_24_month_v2", "Subscriber for 2 years"),
            badge("hypesquad_house_2", "HypeSquad Brilliance"),
            badge("guild_booster_lvl3", "Server boosting since 1 Jan 2021"),
            badge("active_developer", "Active Developer"),
        ];
        assert_eq!(tags(&badges, &|_| true), ["Nitro", "Brilliance", "Booster"]);
        assert_eq!(tags(&badges, &|kind| kind == "other"), ["Brilliance", "Active Developer"]);
        assert!(tags(&badges, &|_| false).is_empty());
    }

    #[test]
    fn unknown_badges_use_a_short_description() {
        assert_eq!(short_name(&badge("new_thing", "Shiny")).as_deref(), Some("Shiny"));
        assert_eq!(short_name(&badge("new_thing", "Originally known as someone#1234")), None);
        assert_eq!(short_name(&badge("new_thing", " ")), None);
    }
}
