//! CopyUserMention: Equicord's plugin of the same name for Phoenix. A user's
//! menu gets Copy User Mention, which copies `<@id>`: pasted into a message,
//! it mentions them.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_COPY, MENU_USER, MenuClick, MenuItem, Menus, Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::clicked_id;

const ITEM: &str = "copy-user-mention";

/// The mention of the user with this ID.
fn mention(id: u64) -> String {
    format!("<@{id}>")
}

struct CopyUserMention {
    host: Host,
    menus: Menus,
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    let Some(id) = clicked_id(click.target, "user") else { return };
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&mention(id))) {
        Ok(()) => host.log(LogLevel::INFO, "copied a user mention"),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the mention: {status}")),
    }
}

impl Plugin for CopyUserMention {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("CopyUserMention", "Adds Copy User Mention to a user's menu.")?;
        settings.set_items(&[SettingsItem::Text { title: "Copy User Mention", subtitle: "On a user's menu: <@id>, which mentions them" }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem { menu: MENU_USER, id: ITEM, label: "Copy User Mention", flags: 0, icon: MENU_ICON_COPY }])
    }
}

export_plugin! {
    type: CopyUserMention,
    id: "protonncord.copy-user-mention",
    name: "CopyUserMention",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_mention_is_the_id_in_brackets() {
        assert_eq!(super::mention(175_928_847_299_117_063), "<@175928847299117063>");
    }
}
