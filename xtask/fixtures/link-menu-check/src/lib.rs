//! Test only, for `cargo xtask plugin-check link-menu-check`: an item shown
//! when a message's menu was opened on a link, which copies "link <url>"
//! for the link, so the check can compare it with Phoenix's own Copy Link.
//! No bundled plugin adds link items yet.

use protoncord_phoenix_api::{Host, LogLevel, MENU_ICON_LINK, MENU_LINK, MenuItem, Menus, Plugin, Status, export_plugin};
use protonncord_plugin_kit::clicked_link;

struct Check {
    host: Host,
    menus: Menus,
}

impl Plugin for Check {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let host = self.host;
        self.menus.set_handler(move |click| {
            let Some(url) = clicked_link(click.target) else {
                host.log(LogLevel::WARN, "a click on a link's item came without the link");
                return;
            };
            match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&format!("link {url}"))) {
                Ok(()) => host.log(LogLevel::INFO, "copied the link"),
                Err(status) => host.log(LogLevel::WARN, &format!("could not copy the link: {status}")),
            }
        })?;
        self.menus.set_items(&[MenuItem { menu: MENU_LINK, id: "check", label: "Link Menu Check", flags: 0, icon: MENU_ICON_LINK }])
    }
}

export_plugin! {
    type: Check,
    id: "protoncord.link-menu-check",
    name: "Link menu check",
    version: "0.1.0",
    capabilities: ["menus", "desktop"]
}
