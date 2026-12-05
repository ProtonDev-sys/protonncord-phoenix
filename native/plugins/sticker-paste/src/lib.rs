//! StickerPaste: Equicord's plugin of the same name for Phoenix. Picking a
//! sticker puts its link in the message box, at the cursor, instead of
//! sending it.
//! The host types the link; the plugin only asks for it.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, export_plugin};

const DESCRIPTION: &str = "Picking a sticker puts its link in the message box instead of sending it.";
/// The rule the host applies to Phoenix's sticker picks.
const RULES: &str = r#"{"sticker_picker": {"pick": "insert"}}"#;

struct StickerPaste {
    host: Host,
}

impl Plugin for StickerPaste {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("StickerPaste", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Sticker picker",
            subtitle: "Add text around the link, then send it yourself",
        }])?;
        // The host drops the rule again when the plugin unloads.
        self.host.expressions()?.set_rules(RULES)
    }
}

export_plugin! {
    type: StickerPaste,
    id: "protonncord.sticker-paste",
    name: "StickerPaste",
    version: "0.1.0",
    capabilities: ["expressions", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn asks_for_picks_in_the_message_box() {
        let rules: serde_json::Value = serde_json::from_str(super::RULES).unwrap();
        assert_eq!(rules, serde_json::json!({"sticker_picker": {"pick": "insert"}}));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["subtitle"], "Add text around the link, then send it yourself");
        assert_eq!(manifest["capabilities"], serde_json::json!(["expressions", "settings"]));
    }
}
