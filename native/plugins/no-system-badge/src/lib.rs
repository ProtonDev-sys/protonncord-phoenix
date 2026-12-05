//! NoSystemBadge: Equicord's plugin of the same name for Phoenix. Discord's
//! taskbar button shows no unread badge.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_NO_SYSTEM_BADGE, export_plugin};

struct NoSystemBadge {
    host: Host,
}

impl Plugin for NoSystemBadge {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("NoSystemBadge", "No unread badge on Discord's taskbar button.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Badge",
            subtitle: "Switched off, it comes back with the next unread change",
        }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_NO_SYSTEM_BADGE)
    }
}

export_plugin! {
    type: NoSystemBadge,
    id: "protonncord.no-system-badge",
    name: "NoSystemBadge",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
