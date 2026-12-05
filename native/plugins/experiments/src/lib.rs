//! Experiments: Vencord's plugin of the same name for Phoenix. User
//! Settings lists Discord's staff-only pages: Experiments, Build Overrides
//! and Developer Options. The account is not made staff; the pages show
//! what they hold for anyone.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_EXPERIMENTS, export_plugin};

const DESCRIPTION: &str = "Shows Discord's Experiments, Build Overrides and Developer Options pages in User Settings.";

struct Experiments {
    host: Host,
}

impl Plugin for Experiments {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("Experiments", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Where",
            subtitle: "User Settings, under Staff Only. Experiment overrides you set there change this client only",
        }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_EXPERIMENTS)
    }
}

export_plugin! {
    type: Experiments,
    id: "protonncord.experiments",
    name: "Experiments",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
