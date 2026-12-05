//! SpotifyActivityToggle: Equicord's plugin of the same name for Phoenix. A
//! button beside the message box turns showing what you listen to on
//! Spotify on and off. Off, the presence Phoenix sends leaves out the
//! Spotify activity; the Spotify connection's own "Display on profile"
//! setting is not changed.

use protoncord_phoenix_api::{Host, Plugin, Status, export_plugin, options::Opt};
use protonncord_plugin_kit::presence::{Toggle, ToggleSpec, is_spotify};

const OPTIONS: &[Opt] = &[
    Opt::section("Spotify activity", ""),
    Opt::switch("share", "Share Spotify", "Others see what you listen to on Spotify", true),
    Opt::switch("button", "Composer button", "A button beside the message box turns sharing on and off", true),
];

const SPEC: ToggleSpec = ToggleSpec {
    name: "SpotifyActivityToggle",
    description: "A button beside the message box turns showing your Spotify activity on and off.",
    options: OPTIONS,
    icon: "SpotifyNeutral",
    shown_tip: "Turn off Spotify activity",
    hidden_tip: "Turn on Spotify activity",
    hides: is_spotify,
};

struct SpotifyActivityToggle(Toggle);

impl Plugin for SpotifyActivityToggle {
    fn new(host: Host) -> Result<Self, Status> {
        Toggle::new(host, &SPEC).map(Self)
    }

    fn start(&mut self) -> Result<(), Status> {
        self.0.start()
    }
}

export_plugin! {
    type: SpotifyActivityToggle,
    id: "protonncord.spotify-activity-toggle",
    name: "SpotifyActivityToggle",
    version: "0.1.0",
    capabilities: ["presence", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::presence::without;

    #[test]
    fn hides_spotify_and_keeps_other_music() {
        let presence = r#"{"activities":[
            {"name":"Spotify","type":2,"party":{"id":"spotify:1"}},
            {"name":"Radio","type":2},
            {"name":"Chess","type":0}]}"#;
        let answer = without(presence, is_spotify).unwrap();
        assert_eq!(answer, r#"{"activities":[{"name":"Radio","type":2},{"name":"Chess","type":0}]}"#);
    }
}
