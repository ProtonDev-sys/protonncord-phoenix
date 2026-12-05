//! NoMaskedUrlPaste: Vencord's plugin of the same name for Phoenix. Pasting
//! a link while text is selected in the message box replaces the text with
//! the link, as any paste does, instead of making `[text](link)`.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_NO_MASKED_PASTE, export_plugin};

const DESCRIPTION: &str = "Pasting a link over selected text pastes the link, not a masked link.";

struct NoMaskedUrlPaste {
    host: Host,
}

impl Plugin for NoMaskedUrlPaste {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("NoMaskedUrlPaste", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Masked links",
            subtitle: "You can still write [text](link) yourself",
        }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_NO_MASKED_PASTE)
    }
}

export_plugin! {
    type: NoMaskedUrlPaste,
    id: "protonncord.no-masked-url-paste",
    name: "NoMaskedUrlPaste",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
