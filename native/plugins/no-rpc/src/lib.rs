//! NoRPC: Equicord's plugin of the same name for Phoenix. Other programs on
//! this computer cannot talk to Discord through its local RPC, neither its
//! WebSocket port nor its `discord-ipc` pipe.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_NO_RPC, export_plugin};

struct NoRpc {
    host: Host,
}

impl Plugin for NoRpc {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("NoRPC", "Other programs on this computer cannot talk to Discord through its local RPC.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Local RPC",
            subtitle: "Games and apps that show what you do will not find Discord",
        }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_NO_RPC)
    }
}

export_plugin! {
    type: NoRpc,
    id: "protonncord.no-rpc",
    name: "NoRPC",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
