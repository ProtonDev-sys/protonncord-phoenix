//! KeepCurrentChannel: Vencord's plugin of the same name for Phoenix.
//! Phoenix opens the channel you last had open when it starts again.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, export_plugin};

const DESCRIPTION: &str = "Open the channel you were in when Discord starts.";

struct KeepCurrentChannel {
    host: Host,
}

impl Plugin for KeepCurrentChannel {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("KeepCurrentChannel", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "On start",
            subtitle: "Opens the last channel or DM you had open",
        }])?;
        let navigation = self.host.navigation()?;
        // Each channel the user opens is the one to come back to. It stays
        // when the plugin stops, and is used only while it is switched on.
        navigation.watch(move |channel| {
            let _ = navigation.set_start_channel(channel);
        })
    }
}

export_plugin! {
    type: KeepCurrentChannel,
    id: "protonncord.keep-current-channel",
    name: "KeepCurrentChannel",
    version: "0.1.0",
    capabilities: ["navigation", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: serde_json::Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["id"], "protonncord.keep-current-channel");
        assert_eq!(manifest["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], super::DESCRIPTION);
        assert_eq!(manifest["settings"]["items"][0]["subtitle"], "Opens the last channel or DM you had open");
        assert_eq!(manifest["capabilities"], serde_json::json!(["navigation", "settings"]));
        assert_eq!(
            manifest["permissions"],
            serde_json::json!({"account": ["conversations"], "discord": ["interface"]})
        );
        assert_eq!(manifest["enabled"], false);
    }
}
