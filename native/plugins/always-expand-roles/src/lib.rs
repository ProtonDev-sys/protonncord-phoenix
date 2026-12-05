//! AlwaysExpandRoles: Vencord's plugin of the same name for Phoenix. A
//! profile lists all of a member's roles at once, without the View All
//! Roles pill.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_EXPAND_ROLES, export_plugin};

struct AlwaysExpandRoles {
    host: Host,
}

impl Plugin for AlwaysExpandRoles {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("AlwaysExpandRoles", "A profile lists all of a member's roles.")?;
        settings.set_items(&[SettingsItem::Text { title: "Roles", subtitle: "Every role shows, with no View All Roles pill" }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_EXPAND_ROLES)
    }
}

export_plugin! {
    type: AlwaysExpandRoles,
    id: "protonncord.always-expand-roles",
    name: "AlwaysExpandRoles",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
