//! YoutubeAdblock: Vencord's plugin of the same name for Phoenix. YouTube
//! embeds play without ads. The host adds its own script to the players'
//! views; the plugin only turns it on.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, TWEAK_YOUTUBE_ADBLOCK, UNSUPPORTED, export_plugin};

const TITLE: &str = "YoutubeAdblock";
const DESCRIPTION: &str = "YouTube embeds play without ads.";

struct YoutubeAdblock {
    host: Host,
}

impl Plugin for YoutubeAdblock {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page(TITLE, DESCRIPTION)?;
        // The host turns it off again when the plugin unloads.
        let result = self.host.client()?.on(TWEAK_YOUTUBE_ADBLOCK);
        let note = match result {
            Ok(()) => "The player is changed when it starts: a video already playing keeps its ads",
            Err(UNSUPPORTED) => "This Phoenix build cannot change YouTube's player",
            Err(_) => "Could not change YouTube's player",
        };
        settings.set_items(&[SettingsItem::Text { title: "Players", subtitle: note }])?;
        match result {
            // Said on the page; the plugin stays on.
            Err(UNSUPPORTED) => Ok(()),
            result => result,
        }
    }
}

export_plugin! {
    type: YoutubeAdblock,
    id: "protonncord.youtube-adblock",
    name: "YoutubeAdblock",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
