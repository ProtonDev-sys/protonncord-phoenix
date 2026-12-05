//! FavEmojiFirst: Vencord's FavoriteEmojiFirst for Phoenix. Typing `:name`
//! in the message box lists the account's favourite emojis that match
//! first; the rest follow in Phoenix's order.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, export_plugin};

const DESCRIPTION: &str = "Your favourite emojis come first when you type :name in the message box.";
/// The rule the host applies in Phoenix's emoji search.
const RULES: &str = r#"{"emoji_autocomplete": {"favorites": "first"}}"#;

struct FavEmojiFirst {
    host: Host,
}

impl Plugin for FavEmojiFirst {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("FavEmojiFirst", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Autocomplete",
            subtitle: "Favourites that match go to the top, in Phoenix's order",
        }])?;
        // The host drops the rule again when the plugin unloads.
        self.host.expressions()?.set_rules(RULES)
    }
}

export_plugin! {
    type: FavEmojiFirst,
    id: "protonncord.fav-emoji-first",
    name: "FavEmojiFirst",
    version: "0.1.0",
    capabilities: ["expressions", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn asks_for_favourites_first() {
        let rules: serde_json::Value = serde_json::from_str(super::RULES).unwrap();
        assert_eq!(rules, serde_json::json!({"emoji_autocomplete": {"favorites": "first"}}));
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["subtitle"], "Favourites that match go to the top, in Phoenix's order");
        assert_eq!(manifest["capabilities"], serde_json::json!(["expressions", "settings"]));
    }
}
