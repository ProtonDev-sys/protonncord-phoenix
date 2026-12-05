//! Test only, for `cargo xtask plugin-check server-menu-check`: an item on
//! a server's menu that copies "server <id>" for the server it was opened
//! on, so the check can compare it with Phoenix's own Copy Server ID. No
//! bundled plugin adds to the server menu yet.

use protoncord_phoenix_api::{Host, LogLevel, MENU_GUILD, MENU_ICON_ID, MenuItem, Menus, Plugin, Status, export_plugin};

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
            let id = serde_json::from_str::<serde_json::Value>(click.target)
                .ok()
                .and_then(|target| target["guild"]["id"].as_str().map(str::to_owned));
            let Some(id) = id else {
                host.log(LogLevel::WARN, "a click on the server menu came without a server");
                return;
            };
            match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&format!("server {id}"))) {
                Ok(()) => host.log(LogLevel::INFO, "copied the server's ID"),
                Err(status) => host.log(LogLevel::WARN, &format!("could not copy the server's ID: {status}")),
            }
        })?;
        self.menus.set_items(&[MenuItem { menu: MENU_GUILD, id: "check", label: "Server Menu Check", flags: 0, icon: MENU_ICON_ID }])
    }
}

export_plugin! {
    type: Check,
    id: "protoncord.server-menu-check",
    name: "Server menu check",
    version: "0.1.0",
    capabilities: ["menus", "desktop"]
}
