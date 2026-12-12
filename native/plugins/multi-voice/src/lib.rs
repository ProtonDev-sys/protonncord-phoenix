//! MultiVoice: each signed-in account can be in a voice call at once.
//! Phoenix runs every account in one process and gives one of them the
//! call: joining on another account hangs up the first. While this plugin
//! is on, the host gives each account a voice slot of its own (the
//! `multi-voice` client tweak), so joining on one leaves the others' calls
//! as they are.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_MULTI_VOICE, export_plugin};

struct MultiVoice {
    host: Host,
}

impl Plugin for MultiVoice {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("MultiVoice", "Each of your signed-in accounts can be in a voice call at once.")?;
        settings.set_items(&[
            SettingsItem::Text { title: "Joining", subtitle: "A call on one account no longer hangs up another's" },
            SettingsItem::Text { title: "Switching off", subtitle: "Calls going on stay until you leave them" },
        ])?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_MULTI_VOICE)
    }
}

export_plugin! {
    type: MultiVoice,
    id: "protonncord.multi-voice",
    name: "MultiVoice",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
