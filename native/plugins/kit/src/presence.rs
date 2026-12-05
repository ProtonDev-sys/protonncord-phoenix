//! Changing the activities in a presence on its way to Discord, for hooks of
//! `protoncord.presence`.

use serde_json::{Value, json};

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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn reads_types_by_name() {
        assert_eq!(kind_named("Listening to"), Some(LISTENING));
        assert_eq!(kind_named(" watching "), Some(WATCHING));
        assert_eq!(kind_named("Competing in"), Some(COMPETING));
        assert_eq!(kind_named("sleeping"), None);
        assert_eq!(kind(&json!({"name": "x"})), PLAYING);
    }
}
