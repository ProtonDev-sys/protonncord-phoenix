//! NoServerEmojis: Vencord's plugin of the same name for Phoenix. Typing
//! `:name` in the message box offers only standard emojis; server emojis
//! stay in the emoji picker.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, export_plugin};

const DESCRIPTION: &str = "Only standard emojis when you type :name in the message box.";
/// The rule the host applies in Phoenix's emoji search.
const RULES: &str = r#"{"emoji_autocomplete": {"servers": "none"}}"#;

struct NoServerEmojis {
    host: Host,
}

impl Plugin for NoServerEmojis {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("NoServerEmojis", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Autocomplete",
            subtitle: "Server emojis stay in the emoji picker",
        }])?;
        // The host drops the rule again when the plugin unloads.
        self.host.expressions()?.set_rules(RULES)
    }
}

export_plugin! {
    type: NoServerEmojis,
    id: "protonncord.no-server-emojis",
    name: "NoServerEmojis",
    version: "0.1.0",
    capabilities: ["expressions", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn asks_for_standard_emojis_only() {
        let rules: serde_json::Value = serde_json::from_str(super::RULES).unwrap();
        assert_eq!(rules, serde_json::json!({"emoji_autocomplete": {"servers": "none"}}));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["subtitle"], "Server emojis stay in the emoji picker");
        assert_eq!(manifest["capabilities"], serde_json::json!(["expressions", "settings"]));
    }
}
