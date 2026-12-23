//! Changing the activities in a presence on its way to Discord, for hooks of
//! `protoncord.presence`, and a plugin that hides some of them at the press
//! of a composer button.

use protoncord_phoenix_api::{
    COMPOSER_DANGER, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL, Host, PcStr, Status,
    options::{Opt, Options},
};
use serde_json::{Value, json};
use std::{ffi::c_void, sync::Arc};

/// Activity types, as Discord numbers them.
pub const PLAYING: u64 = 0;
pub const STREAMING: u64 = 1;
pub const LISTENING: u64 = 2;
pub const WATCHING: u64 = 3;
pub const CUSTOM_STATUS: u64 = 4;
pub const COMPETING: u64 = 5;

/// The activities of a presence as a hook is given it.
pub fn activities(presence: &str) -> Vec<Value> {
    serde_json::from_str::<Value>(presence)
        .ok()
        .and_then(|presence| presence.get("activities").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

/// A hook's answer that sends `activities`.
pub fn answer(activities: Vec<Value>) -> String {
    json!({ "activities": activities }).to_string()
}

/// The presence with its activities as `change` leaves them, as a hook's
/// answer, or `None` when `change` says it changed nothing.
pub fn edit(presence: &str, change: impl FnOnce(&mut Vec<Value>) -> bool) -> Option<String> {
    let mut list = activities(presence);
    change(&mut list).then(|| answer(list))
}

/// An activity's type, `PLAYING` when it has none.
pub fn kind(activity: &Value) -> u64 {
    activity.get("type").and_then(Value::as_u64).unwrap_or(PLAYING)
}

/// An activity's name.
pub fn name(activity: &Value) -> &str {
    activity.get("name").and_then(Value::as_str).unwrap_or_default()
}

/// An activity's application ID, empty when it has none. Discord gives it
/// as text, and is read as well where it is a number.
pub fn application(activity: &Value) -> String {
    match activity.get("application_id") {
        Some(Value::String(id)) => id.clone(),
        Some(Value::Number(id)) => id.to_string(),
        _ => String::new(),
    }
}

/// A web link as typed, with the `https://` people leave out; `None` for
/// what is not one.
pub fn link(typed: &str) -> Option<String> {
    let typed = typed.trim();
    let whole = if typed.starts_with("https://") || typed.starts_with("http://") { typed.to_owned() } else { format!("https://{typed}") };
    let site = whole.split_once("://")?.1.split(['/', '?', '#']).next()?;
    let is_site = site.contains('.') && !site.starts_with('.') && !site.ends_with('.');
    (is_site && !whole.contains(char::is_whitespace)).then_some(whole)
}

/// A stream's link as Discord takes one: Twitch's or YouTube's.
pub fn stream_link(typed: &str) -> Option<String> {
    let link = link(typed)?;
    let rest = link.split_once("://")?.1;
    let rest = rest.strip_prefix("www.").or_else(|| rest.strip_prefix("m.")).unwrap_or(rest);
    let (site, path) = rest.split_once('/')?;
    if path.is_empty() {
        return None;
    }
    match site {
        "twitch.tv" | "youtube.com" => Some(format!("https://www.{site}/{path}")),
        // A video's short link, which Discord does not take for a stream.
        "youtu.be" => Some(format!("https://www.youtube.com/watch?v={}", path.replacen('?', "&", 1))),
        _ => None,
    }
}

/// A picture as an activity names it: one on Discord, given by its link,
/// by its place there; anything else, such as the ID of an application's
/// own, as it was typed.
pub fn picture(typed: &str) -> String {
    let typed = typed.trim();
    let sites = ["https://cdn.discordapp.com/", "https://media.discordapp.net/"];
    match sites.iter().find_map(|site| typed.strip_prefix(site)) {
        Some(place) => format!("mp:{place}"),
        None => typed.to_owned(),
    }
}

/// Whether the activity is Spotify's: Discord names it Spotify and gives
/// its party an ID starting `spotify:`.
pub fn is_spotify(activity: &Value) -> bool {
    kind(activity) == LISTENING
        && (name(activity) == "Spotify"
            || activity
                .get("party")
                .and_then(|party| party.get("id"))
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with("spotify:")))
}

/// The type a word names: Playing, Streaming, Listening, Watching or
/// Competing, in any case and with or without "to".
pub fn kind_named(word: &str) -> Option<u64> {
    let word = word.trim().to_lowercase();
    let word = word.strip_suffix(" to").unwrap_or(&word);
    Some(match word {
        "playing" | "play" | "game" => PLAYING,
        "streaming" | "stream" => STREAMING,
        "listening" | "listen" => LISTENING,
        "watching" | "watch" => WATCHING,
        "competing" | "compete" | "competing in" => COMPETING,
        _ => return None,
    })
}

/// The presence without the activities `hides` picks, as a hook's answer,
/// or `None` when it has none of them.
pub fn without(presence: &str, hides: fn(&Value) -> bool) -> Option<String> {
    edit(presence, |activities| {
        let before = activities.len();
        activities.retain(|activity| !hides(activity));
        activities.len() != before
    })
}

/// What a [`Toggle`] plugin is: its page, its button, and the activities it
/// hides. Its options must have the switches `share`, whether the
/// activities are shown, and `button`, whether the composer button is.
pub struct ToggleSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub options: &'static [Opt],
    /// One of Phoenix's icons, by name.
    pub icon: &'static str,
    /// The button's tooltip while the activities are shown, and while hidden.
    pub shown_tip: &'static str,
    pub hidden_tip: &'static str,
    pub hides: fn(&Value) -> bool,
}

struct ToggleShared {
    host: Host,
    options: Options,
    spec: &'static ToggleSpec,
}

/// A plugin that hides some of the account's activities while its `share`
/// switch is off; a button beside the message box flips it, red while they
/// are hidden.
pub struct Toggle {
    shared: Arc<ToggleShared>,
}

impl ToggleShared {
    fn show_button(&self) {
        let settings = self.options.settings();
        if !self.options.on("button") {
            let _ = settings.set_composer(0, COMPOSER_HIDDEN, "");
            return;
        }
        let _ = settings.set_composer_icon(self.spec.icon);
        let _ = if self.options.on("share") {
            settings.set_composer(0, COMPOSER_NEUTRAL, self.spec.shown_tip)
        } else {
            settings.set_composer(0, COMPOSER_DANGER, self.spec.hidden_tip)
        };
    }

    fn event(&self, id: &str, value: u8) {
        let changed = if id == COMPOSER_EVENT_ID {
            self.options.set_switch("share", !self.options.on("share"))
        } else {
            self.options.handle(id, value)
        };
        if changed == Ok(true) {
            self.show_button();
            if let Ok(presence) = self.host.presence() {
                let _ = presence.refresh();
            }
        }
    }
}

impl Toggle {
    pub fn new(host: Host, spec: &'static ToggleSpec) -> Result<Self, Status> {
        let options = Options::load(host, spec.options)?;
        Ok(Self { shared: Arc::new(ToggleShared { host, options, spec }) })
    }

    pub fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(shared.spec.name, shared.spec.description)?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_toggle_event), user)? };
        let hook = Arc::clone(shared);
        shared.host.presence()?.set(move |sent| {
            if hook.options.on("share") { None } else { without(sent.json, hook.spec.hides) }
        })?;
        shared.show_button();
        Ok(())
    }
}

unsafe extern "C" fn on_toggle_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<ToggleShared>`.
        let shared = unsafe { &*user.cast::<Arc<ToggleShared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_only_what_it_picks() {
        let presence = r#"{"activities":[{"name":"Custom Status","type":4},{"name":"Chess","type":0}]}"#;
        assert_eq!(without(presence, |activity| kind(activity) == PLAYING).unwrap(), r#"{"activities":[{"name":"Custom Status","type":4}]}"#);
        assert_eq!(without(presence, is_spotify), None);
    }

    #[test]
    fn edits_the_activities_of_a_presence() {
        let presence = r#"{"status":"online","activities":[{"name":"Spotify","type":2,"party":{"id":"spotify:1"}},{"name":"Chess","type":0}]}"#;
        assert_eq!(activities(presence).len(), 2);
        let answer = edit(presence, |list| {
            list.retain(|activity| !is_spotify(activity));
            true
        })
        .unwrap();
        assert_eq!(answer, r#"{"activities":[{"name":"Chess","type":0}]}"#);
        assert_eq!(edit(presence, |_| false), None);
        assert!(activities("not json").is_empty());
    }

    #[test]
    fn streams_are_twitchs_and_youtubes() {
        assert_eq!(stream_link("twitch.tv/someone").as_deref(), Some("https://www.twitch.tv/someone"));
        assert_eq!(stream_link("https://www.youtube.com/watch?v=a").as_deref(), Some("https://www.youtube.com/watch?v=a"));
        assert_eq!(stream_link("https://youtu.be/a?t=5").as_deref(), Some("https://www.youtube.com/watch?v=a&t=5"));
        for not in ["", "twitch.tv", "twitch.tv/", "https://evil.example/twitch.tv/x", "nottwitch.tv/x"] {
            assert_eq!(stream_link(not), None, "{not}");
        }
        assert_eq!(link(" example.org/a ").as_deref(), Some("https://example.org/a"));
        assert_eq!(link("no link"), None);
        assert_eq!(link("localhost"), None);
    }

    #[test]
    fn a_picture_on_discord_is_its_place_there() {
        assert_eq!(picture(" https://cdn.discordapp.com/attachments/1/2/a.png?ex=1 "), "mp:attachments/1/2/a.png?ex=1");
        assert_eq!(picture("https://media.discordapp.net/a.png"), "mp:a.png");
        assert_eq!(picture("1234567890"), "1234567890");
        assert_eq!(picture("mp:external/x"), "mp:external/x");
    }

    #[test]
    fn an_application_id_is_text_or_a_number() {
        assert_eq!(application(&json!({"application_id": "12"})), "12");
        assert_eq!(application(&json!({"application_id": 12})), "12");
        assert_eq!(application(&json!({"application_id": null})), "");
    }

    #[test]
    fn reads_types_by_name() {
        assert_eq!(kind_named("Listening to"), Some(LISTENING));
        assert_eq!(kind_named(" watching "), Some(WATCHING));
        assert_eq!(kind_named("Competing in"), Some(COMPETING));
        assert_eq!(kind_named("sleeping"), None);
        assert_eq!(kind(&json!({"name": "x"})), PLAYING);
    }
}
