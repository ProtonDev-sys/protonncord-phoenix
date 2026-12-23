//! YoutubeAdblock: Vencord's plugin of the same name for Phoenix. YouTube
//! embeds play without ads. The host adds its own script to the players'
//! views; the plugin only turns it on.

use protoncord_phoenix_api::{Host, Plugin, Status, TWEAK_YOUTUBE_ADBLOCK, export_plugin};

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
        self.host.settings()?.publish_page(TITLE, DESCRIPTION)?;
        // The host turns it off again when the plugin unloads.
        self.host.client()?.on(TWEAK_YOUTUBE_ADBLOCK)
    }
}

export_plugin! {
    type: YoutubeAdblock,
    id: "protonncord.youtube-adblock",
    name: "YoutubeAdblock",
    version: "0.1.0",
    capabilities: ["client", "settings"]
}
