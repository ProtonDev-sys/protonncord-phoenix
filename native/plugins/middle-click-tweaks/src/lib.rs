//! MiddleClickTweaks: Equicord's plugin of the same name for Phoenix, with
//! its open scope set to links and media. Middle-clicking a link or an
//! image does not open it in the browser. Its paste settings are for Linux,
//! where a middle click pastes; Windows has no such paste.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_NO_MIDDLE_CLICK_OPEN, export_plugin};

struct MiddleClickTweaks {
    host: Host,
}

impl Plugin for MiddleClickTweaks {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("MiddleClickTweaks", "Middle-clicking a link or an image does not open it in the browser.")?;
        settings.set_items(&[SettingsItem::Text { title: "Links and images", subtitle: "A left click still opens them" }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_NO_MIDDLE_CLICK_OPEN)
    }
}

export_plugin! {
    type: MiddleClickTweaks,
    id: "protonncord.middle-click-tweaks",
    name: "MiddleClickTweaks",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
