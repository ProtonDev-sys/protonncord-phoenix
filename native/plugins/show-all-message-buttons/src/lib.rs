//! ShowAllMessageButtons: Vencord's plugin of the same name for Phoenix. A
//! message's hover bar shows the buttons it shows while Shift is held, such
//! as Copy Message ID, Copy Link, Mark Unread and Pin, without Shift.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_SHOW_ALL_MESSAGE_BUTTONS, export_plugin};

const DESCRIPTION: &str = "A message's hover bar always shows the buttons it shows with Shift held.";

struct ShowAllMessageButtons {
    host: Host,
}

impl Plugin for ShowAllMessageButtons {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("ShowAllMessageButtons", DESCRIPTION)?;
        settings.set_items(&[SettingsItem::Text {
            title: "Buttons",
            subtitle: "Copy Message ID, Copy Link, Mark Unread, Pin and the others the message allows",
        }])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_SHOW_ALL_MESSAGE_BUTTONS)
    }
}

export_plugin! {
    type: ShowAllMessageButtons,
    id: "protonncord.show-all-message-buttons",
    name: "ShowAllMessageButtons",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
