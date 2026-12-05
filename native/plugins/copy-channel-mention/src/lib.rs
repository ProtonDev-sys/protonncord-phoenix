//! CopyChannelMention: Equicord's plugin of the same name for Phoenix. A
//! channel's menu gets Copy Channel Mention, which copies `<#id>`: pasted
//! into a message, it links to the channel.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_CHANNEL, MENU_ICON_COPY, MenuClick, MenuItem, Menus, Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::clicked_id;

const ITEM: &str = "copy-channel-mention";

/// The mention of the channel with this ID.
fn mention(id: u64) -> String {
    format!("<#{id}>")
}

struct CopyChannelMention {
    host: Host,
    menus: Menus,
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    let Some(id) = clicked_id(click.target, "channel") else { return };
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&mention(id))) {
        Ok(()) => host.log(LogLevel::INFO, "copied a channel mention"),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the mention: {status}")),
    }
}

impl Plugin for CopyChannelMention {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("CopyChannelMention", "Adds Copy Channel Mention to a channel's menu.")?;
        settings.set_items(&[SettingsItem::Text { title: "Copy Channel Mention", subtitle: "On a channel's menu: <#id>, which links to it" }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem { menu: MENU_CHANNEL, id: ITEM, label: "Copy Channel Mention", flags: 0, icon: MENU_ICON_COPY }])
    }
}

export_plugin! {
    type: CopyChannelMention,
    id: "protonncord.copy-channel-mention",
    name: "CopyChannelMention",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_mention_is_the_id_after_a_hash() {
        assert_eq!(super::mention(175_928_847_299_117_063), "<#175928847299117063>");
    }
}
