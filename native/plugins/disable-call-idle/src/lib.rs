//! DisableCallIdle: Equicord's plugin of the same name for Phoenix.
//! Discord no longer ends a DM call after you have been alone in it for a
//! few minutes.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_DISABLE_CALL_IDLE, export_plugin};

struct DisableCallIdle {
    host: Host,
}

impl Plugin for DisableCallIdle {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page(
            "DisableCallIdle",
            "Discord no longer ends a DM call after you have been alone in it for a few minutes.",
        )?;
        settings.set_items(&[SettingsItem::Text { title: "Calls", subtitle: "Leave a call yourself when you are done" }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_DISABLE_CALL_IDLE)
    }
}

export_plugin! {
    type: DisableCallIdle,
    id: "protonncord.disable-call-idle",
    name: "DisableCallIdle",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
