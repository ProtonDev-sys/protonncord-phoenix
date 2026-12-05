//! BetterActivities: Equicord's plugin of the same name for Phoenix. In the
//! member list, a row gets an icon after the name for each kind of
//! activity, and the line under the name lists every activity, where
//! Phoenix shows only the first.
//!
//! Phoenix's member list takes no images from plugins, so the icons are
//! symbols, not the activities' own pictures. Phoenix's profile popout is
//! not changed: the member list's line is where all activities show.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    header::Decoration,
    member_list::{Listed, listed},
};
use serde_json::Value;
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const TITLE: &str = "BetterActivities";
const DESCRIPTION: &str = "Shows everything people are doing in the member list.";

const OPTIONS: &[Opt] = &[
    Opt::switch("icons", "Icons", "🎮 🎧 📺 🏆 📡 after the name, one for each kind of activity", true),
    Opt::switch("all", "All activities", "The line under the name lists every activity", true),
    Opt::switch("special_first", "Special first", "Spotify and Twitch before other activities", true),
    Opt::switch("no_games", "No games", "Leave out what people are playing", false),
];

/// Discord's activity types.
const PLAYING: u64 = 0;
const STREAMING: u64 = 1;
const LISTENING: u64 = 2;
const WATCHING: u64 = 3;
const CUSTOM: u64 = 4;
const COMPETING: u64 = 5;

#[derive(Clone, Copy, Default)]
struct Choices {
    icons: bool,
    all: bool,
    special_first: bool,
    no_games: bool,
}

/// What the row shows differently: icons after the name, and the line
/// under it (`""` for none).
#[derive(Debug, Default, PartialEq)]
struct Shown {
    icons: Option<String>,
    line: Option<String>,
}

fn kind(activity: &Value) -> Option<u64> {
    activity["type"].as_u64()
}

fn icon(activity: &Value) -> Option<&'static str> {
    match kind(activity)? {
        PLAYING => Some("🎮"),
        STREAMING => Some("📡"),
        LISTENING => Some("🎧"),
        WATCHING => Some("📺"),
        COMPETING => Some("🏆"),
        _ => None,
    }
}

/// An activity as Discord words it: `Playing Chess`.
fn worded(activity: &Value) -> Option<String> {
    let name = activity["name"].as_str().map(str::trim).filter(|name| !name.is_empty())?;
    let verb = match kind(activity)? {
        PLAYING => "Playing",
        STREAMING => "Streaming",
        LISTENING => "Listening to",
        WATCHING => "Watching",
        COMPETING => "Competing in",
        _ => return None,
    };
    Some(format!("{verb} {name}"))
}

/// Spotify and Twitch, which Equicord puts first.
fn special(activity: &Value) -> bool {
    let name = activity["name"].as_str().unwrap_or_default();
    (kind(activity) == Some(LISTENING) && name.eq_ignore_ascii_case("Spotify"))
        || (kind(activity) == Some(STREAMING) && name.eq_ignore_ascii_case("Twitch"))
}

fn shown(member: &Listed, choices: Choices) -> Shown {
    let Some(presence) = member.presence.as_ref() else { return Shown::default() };
    // A custom status is drawn before any activity, so the line is left.
    let custom = presence.activities.iter().any(|activity| {
        kind(activity) == Some(CUSTOM)
            && (activity["state"].as_str().is_some_and(|state| !state.trim().is_empty()) || !activity["emoji"].is_null())
    });
    let everything: Vec<&Value> = presence.activities.iter().filter(|activity| icon(activity).is_some()).collect();
    let mut kept: Vec<&Value> = everything
        .iter()
        .copied()
        .filter(|activity| !(choices.no_games && kind(activity) == Some(PLAYING)))
        .collect();
    if choices.special_first {
        // A stable sort: the rest keep Discord's order.
        kept.sort_by_key(|activity| !special(activity));
    }
    let mut icons: Vec<&str> = Vec::new();
    for symbol in kept.iter().filter_map(|activity| icon(activity)) {
        if !icons.contains(&symbol) {
            icons.push(symbol);
        }
    }
    let words: Vec<String> = kept.iter().filter_map(|activity| worded(activity)).collect();
    let line = if custom {
        None
    } else if choices.all && words.len() > 1 {
        Some(words.join(" · "))
    } else if choices.no_games && everything.first().and_then(|activity| kind(activity)) == Some(PLAYING) {
        // Phoenix would show the game: show the next activity, or nothing.
        Some(words.first().cloned().unwrap_or_default())
    } else {
        None
    };
    Shown { icons: (choices.icons && !icons.is_empty()).then(|| icons.join(" ")), line }
}

struct BetterActivities {
    host: Host,
    options: Arc<Options>,
}

impl BetterActivities {
    fn choices(options: &Options) -> Choices {
        Choices {
            icons: options.on("icons"),
            all: options.on("all"),
            special_first: options.on("special_first"),
            no_games: options.on("no_games"),
        }
    }
}

impl Plugin for BetterActivities {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        let host = self.host;
        let logged = AtomicUsize::new(0);
        self.host.member_list()?.set(move |row| {
            let shown = shown(&listed(row.json)?, Self::choices(&options));
            if shown == Shown::default() {
                return None;
            }
            if logged.fetch_add(1, Ordering::Relaxed) < 3 {
                let icons = shown.icons.as_deref().unwrap_or_default();
                let line = shown.line.as_deref().unwrap_or_default();
                host.log(LogLevel::INFO, &format!("showed the activities \"{icons}\" with the line \"{line}\""));
            }
            Decoration { tags: shown.icons.into_iter().collect(), subtitle: shown.line, ..Decoration::default() }.answer()
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<BetterActivities>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && let Ok(members) = plugin.host.member_list()
        {
            let _ = members.refresh();
        }
    });
}

export_plugin! {
    type: BetterActivities,
    id: "protonncord.better-activities",
    name: "BetterActivities",
    version: "0.1.0",
    capabilities: ["member_list", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::member_list::Presence;
    use serde_json::json;

    const DEFAULTS: Choices = Choices { icons: true, all: true, special_first: true, no_games: false };

    fn doing(activities: Vec<Value>) -> Listed {
        Listed { presence: Some(Presence { status: "online".into(), client_status: Vec::new(), activities }), ..Listed::default() }
    }

    fn game() -> Value {
        json!({"type": PLAYING, "name": "Chess"})
    }

    fn spotify() -> Value {
        json!({"type": LISTENING, "name": "Spotify", "details": "Song"})
    }

    #[test]
    fn every_activity_is_listed_special_first() {
        let member = doing(vec![game(), json!({"type": WATCHING, "name": "Jazz"}), spotify()]);
        let shown = shown(&member, DEFAULTS);
        assert_eq!(shown.icons.as_deref(), Some("🎧 🎮 📺"));
        assert_eq!(shown.line.as_deref(), Some("Listening to Spotify · Playing Chess · Watching Jazz"));
        let plain = super::shown(&member, Choices { special_first: false, ..DEFAULTS });
        assert_eq!(plain.line.as_deref(), Some("Playing Chess · Watching Jazz · Listening to Spotify"));
    }

    #[test]
    fn one_activity_or_a_custom_status_keeps_phoenix_s_line() {
        assert_eq!(shown(&doing(vec![game()]), DEFAULTS), Shown { icons: Some("🎮".into()), line: None });
        let status = json!({"type": CUSTOM, "name": "Custom Status", "state": "busy"});
        let shown = shown(&doing(vec![status, game(), spotify()]), DEFAULTS);
        assert_eq!((shown.icons.as_deref(), shown.line), (Some("🎧 🎮"), None));
        assert_eq!(super::shown(&Listed::default(), DEFAULTS), Shown::default());
    }

    #[test]
    fn games_can_be_left_out() {
        let no_games = Choices { no_games: true, all: false, ..DEFAULTS };
        let shown = shown(&doing(vec![game(), spotify()]), no_games);
        assert_eq!(shown, Shown { icons: Some("🎧".into()), line: Some("Listening to Spotify".into()) });
        assert_eq!(super::shown(&doing(vec![game()]), no_games), Shown { icons: None, line: Some(String::new()) });
        assert_eq!(super::shown(&doing(vec![spotify(), game()]), no_games).line, None);
    }

    #[test]
    fn icons_can_be_turned_off() {
        let shown = shown(&doing(vec![game(), spotify()]), Choices { icons: false, ..DEFAULTS });
        assert_eq!(shown.icons, None);
        assert!(shown.line.is_some());
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!((&manifest["description"], &manifest["settings"]["description"]), (&DESCRIPTION.into(), &DESCRIPTION.into()));
        let items = manifest["settings"]["items"].as_array().unwrap();
        for (item, option) in items.iter().zip(OPTIONS) {
            let Opt::Switch { id, title, subtitle, default } = *option else { panic!() };
            assert_eq!((&item["id"], &item["title"], &item["subtitle"], &item["checked"]), (&id.into(), &title.into(), &subtitle.into(), &default.into()));
        }
        assert_eq!(items.len(), OPTIONS.len());
        assert_eq!(manifest["capabilities"], json!(["member_list", "settings", "storage"]));
    }
}
