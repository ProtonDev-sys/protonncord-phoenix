//! MultiVoice: each signed-in account can be in a voice call at once.
//! Phoenix runs every account in one process and gives one of them the
//! call: joining on another account hangs up the first. While this plugin
//! is on, the host gives each account a voice slot of its own (the
//! `multi-voice` client tweak), so joining on one leaves the others' calls
//! as they are.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_MULTI_VOICE, UNSUPPORTED, export_plugin};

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
        // The host turns it off again when the plugin unloads.
        let result = self.host.client()?.on(TWEAK_MULTI_VOICE);
        let why = match result {
            Ok(()) => None,
            Err(UNSUPPORTED) => Some("This Phoenix build cannot keep a call on each account"),
            Err(_) => Some("Could not change how calls are joined"),
        };
        if let Some(why) = why {
            settings.set_items(&[SettingsItem::Text { title: "Not working", subtitle: why }])?;
        }
        match result {
            // Said on the page; the plugin stays on.
            Err(UNSUPPORTED) => Ok(()),
            result => result,
        }
    }
}

export_plugin! {
    type: MultiVoice,
    id: "protonncord.multi-voice",
    name: "MultiVoice",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
