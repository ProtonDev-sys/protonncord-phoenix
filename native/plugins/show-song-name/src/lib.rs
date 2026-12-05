//! ShowSongName: Equicord's plugin of the same name for Phoenix. When the
//! line under someone's name in the member list shows what they listen to,
//! it names the song, from the activity's details, not the app.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, SettingsItem, Status, export_plugin};
use protonncord_plugin_kit::{
    header::Decoration,
    member_list::{Listed, listed},
};
use std::sync::atomic::{AtomicUsize, Ordering};

const TITLE: &str = "ShowSongName";
const DESCRIPTION: &str = "Shows the song someone listens to in the member list, not just Spotify.";
const ITEM: (&str, &str) = ("Member list", "Listening to the song's name, under the person's name");

/// Discord's activity types: a custom status, and listening.
const CUSTOM: u64 = 4;
const LISTENING: u64 = 2;

/// The line to show under `member`'s name: `Listening to <song>` when the
/// activity the line shows is one they listen to with a song named. A
/// custom status is shown before any activity, so it is left.
fn song_line(member: &Listed) -> Option<String> {
    let activities = &member.presence.as_ref()?.activities;
    let custom = activities.iter().any(|activity| {
        activity["type"].as_u64() == Some(CUSTOM)
            && (activity["state"].as_str().is_some_and(|state| !state.trim().is_empty()) || !activity["emoji"].is_null())
    });
    if custom {
        return None;
    }
    let shown = activities.iter().find(|activity| activity["type"].as_u64() != Some(CUSTOM))?;
    if shown["type"].as_u64() != Some(LISTENING) {
        return None;
    }
    let song = shown["details"].as_str().map(str::trim).filter(|song| !song.is_empty())?;
    Some(format!("Listening to {song}"))
}

struct ShowSongName {
    host: Host,
}

impl Plugin for ShowSongName {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text { title: ITEM.0, subtitle: ITEM.1 }])?;
        let host = self.host;
        let shown = AtomicUsize::new(0);
        self.host.member_list()?.set(move |row| {
            let line = song_line(&listed(row.json)?)?;
            if shown.fetch_add(1, Ordering::Relaxed) < 3 {
                host.log(LogLevel::INFO, &format!("showed a song \"{line}\""));
            }
            Decoration::subtitle(line).answer()
        })
    }
}

export_plugin! {
    type: ShowSongName,
    id: "protonncord.show-song-name",
    name: "ShowSongName",
    version: "0.1.0",
    capabilities: ["member_list", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::member_list::Presence;
    use serde_json::Value;

    fn activity(kind: u64, name: &str, details: Option<&str>) -> Value {
        serde_json::json!({"type": kind, "name": name, "details": details})
    }

    fn doing(activities: Vec<Value>) -> Listed {
        Listed { presence: Some(Presence { status: "online".into(), client_status: Vec::new(), activities }), ..Listed::default() }
    }

    #[test]
    fn a_song_is_named() {
        let member = doing(vec![activity(LISTENING, "Spotify", Some("Song"))]);
        assert_eq!(song_line(&member).as_deref(), Some("Listening to Song"));
    }

    #[test]
    fn other_lines_are_left() {
        assert_eq!(song_line(&Listed::default()), None);
        assert_eq!(song_line(&doing(vec![activity(LISTENING, "Spotify", None)])), None);
        assert_eq!(song_line(&doing(vec![activity(0, "Game", None), activity(LISTENING, "Spotify", Some("Song"))])), None);
        let status = serde_json::json!({"type": CUSTOM, "name": "Custom Status", "state": "busy"});
        assert_eq!(song_line(&doing(vec![status, activity(LISTENING, "Spotify", Some("Song"))])), None);
        // A custom status with nothing in it is not drawn.
        let empty = serde_json::json!({"type": CUSTOM, "name": "Custom Status"});
        assert_eq!(song_line(&doing(vec![empty, activity(LISTENING, "Spotify", Some("Song"))])).as_deref(), Some("Listening to Song"));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!((&manifest["description"], &manifest["settings"]["description"]), (&DESCRIPTION.into(), &DESCRIPTION.into()));
        let item = &manifest["settings"]["items"][0];
        assert_eq!((&item["title"], &item["subtitle"]), (&ITEM.0.into(), &ITEM.1.into()));
        assert_eq!(manifest["settings"]["items"].as_array().map(Vec::len), Some(1));
    }
}
