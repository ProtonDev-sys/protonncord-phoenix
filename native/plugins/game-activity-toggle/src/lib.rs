//! GameActivityToggle: Vencord's plugin of the same name for Phoenix. A
//! button beside the message box turns showing the game you play on and
//! off. Off, the presence Phoenix sends leaves out every Playing activity;
//! the account's Activity Privacy setting is not changed.

use protoncord_phoenix_api::{Host, Plugin, Status, export_plugin, options::Opt};
use protonncord_plugin_kit::presence::{PLAYING, Toggle, ToggleSpec, kind};
use serde_json::Value;

const OPTIONS: &[Opt] = &[
    Opt::section("Game activity", ""),
    Opt::switch("share", "Share your game", "Others see the game you are playing", true),
    Opt::switch("button", "Composer button", "A button beside the message box turns sharing on and off", true),
];

/// A game: what Discord shows as Playing.
fn is_game(activity: &Value) -> bool {
    kind(activity) == PLAYING
}

const SPEC: ToggleSpec = ToggleSpec {
    name: "GameActivityToggle",
    description: "A button beside the message box turns showing your game on and off.",
    options: OPTIONS,
    icon: "GameController",
    shown_tip: "Disable Game Activity",
    hidden_tip: "Enable Game Activity",
    hides: is_game,
};

struct GameActivityToggle(Toggle);

impl Plugin for GameActivityToggle {
    fn new(host: Host) -> Result<Self, Status> {
        Toggle::new(host, &SPEC).map(Self)
    }

    fn start(&mut self) -> Result<(), Status> {
        self.0.start()
    }
}

export_plugin! {
    type: GameActivityToggle,
    id: "protonncord.game-activity-toggle",
    name: "GameActivityToggle",
    version: "0.1.0",
    capabilities: ["presence", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::presence::without;

    #[test]
    fn hides_games_and_keeps_the_rest() {
        let presence = r#"{"status":"online","activities":[
            {"name":"Custom Status","type":4,"state":"hi"},
            {"name":"Chess","type":0},
            {"name":"Spotify","type":2},
            {"name":"Untyped game"}]}"#;
        let answer = without(presence, is_game).unwrap();
        assert_eq!(answer, r#"{"activities":[{"name":"Custom Status","state":"hi","type":4},{"name":"Spotify","type":2}]}"#);
        assert_eq!(without(&answer, is_game), None);
    }
}
