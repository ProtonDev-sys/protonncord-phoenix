//! AlwaysTrust: Vencord's plugin of the same name for Phoenix. Links to
//! websites and applications open without the "Leaving Discord" dialog.
//! The list of trusted sites is not changed.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_ALWAYS_TRUST, export_plugin};

struct AlwaysTrust {
    host: Host,
}

impl Plugin for AlwaysTrust {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("AlwaysTrust", "Links open without asking whether you want to leave Discord.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Trusted sites",
            subtitle: "Your list of trusted sites stays as it is",
        }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_ALWAYS_TRUST)
    }
}

export_plugin! {
    type: AlwaysTrust,
    id: "protonncord.always-trust",
    name: "AlwaysTrust",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
