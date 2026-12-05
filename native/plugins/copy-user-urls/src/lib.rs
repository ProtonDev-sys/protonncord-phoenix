//! CopyUserURLs: Vencord's plugin of the same name for Phoenix. A user's
//! menu gets Copy User URL, which copies the link to their profile in
//! angle brackets, so it does not unfurl when pasted into a message.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_LINK, MENU_USER, MenuClick, MenuItem, Menus, Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::clicked_id;

const ITEM: &str = "copy-user-url";

/// The link to the profile of the user with this ID, as it is pasted.
fn user_url(id: u64) -> String {
    format!("<https://discord.com/users/{id}>")
}

struct CopyUserUrls {
    host: Host,
    menus: Menus,
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    let Some(id) = clicked_id(click.target, "user") else { return };
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&user_url(id))) {
        Ok(()) => host.log(LogLevel::INFO, "copied a user URL"),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the user URL: {status}")),
    }
}

impl Plugin for CopyUserUrls {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("CopyUserURLs", "Adds Copy User URL to a user's menu.")?;
        settings.set_items(&[SettingsItem::Text { title: "Copy User URL", subtitle: "On a user's menu: their profile's link" }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem { menu: MENU_USER, id: ITEM, label: "Copy User URL", flags: 0, icon: MENU_ICON_LINK }])
    }
}

export_plugin! {
    type: CopyUserUrls,
    id: "protonncord.copy-user-urls",
    name: "CopyUserURLs",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_url_does_not_unfurl() {
        assert_eq!(super::user_url(175_928_847_299_117_063), "<https://discord.com/users/175928847299117063>");
    }
}
