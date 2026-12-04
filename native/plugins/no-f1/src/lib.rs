//! NoF1: Vencord's plugin of the same name for Phoenix. F1 no longer opens
//! Discord's help centre; Ctrl+Shift+H, the other key for it, still does.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_NO_F1, export_plugin};

struct NoF1 {
    host: Host,
}

impl Plugin for NoF1 {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("NoF1", "F1 no longer opens Discord's help centre.")?;
        settings.set_items(&[SettingsItem::Text { title: "Help", subtitle: "Ctrl+Shift+H still opens the help centre" }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_NO_F1)
    }
}

export_plugin! {
    type: NoF1,
    id: "protonncord.no-f1",
    name: "NoF1",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
