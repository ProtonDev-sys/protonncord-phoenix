//! BetterRoleContext: a server role's menu gets Copy Role Color, which
//! copies the role's colour as `#rrggbb`. Phoenix's own menu already has
//! Open in Server Settings, and Copy Role ID with Developer Mode on.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_COPY, MENU_ROLE, MenuClick, MenuItem, Menus, Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{ClickedRole, clicked_role};

const COLOR: &str = "copy-role-color";

/// What Copy Role Color copies, or why nothing.
fn color(role: &ClickedRole) -> Result<&str, &'static str> {
    match (&role.name, &role.color) {
        (_, Some(color)) => Ok(color),
        (Some(_), None) => Err("the role has no colour"),
        (None, None) => Err("Phoenix has not loaded the role"),
    }
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != COLOR {
        return;
    }
    let Some(role) = clicked_role(click.target) else { return };
    let color = match color(&role) {
        Ok(color) => color,
        Err(why) => {
            host.log(LogLevel::INFO, &format!("nothing was copied: {why}"));
            return;
        }
    };
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(color)) {
        Ok(()) => host.log(LogLevel::INFO, "copied a role's colour"),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the colour: {status}")),
    }
}

struct BetterRoleContext {
    host: Host,
    menus: Menus,
}

impl Plugin for BetterRoleContext {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("BetterRoleContext", "Adds Copy Role Color to a role's menu.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Copy Role Color",
            subtitle: "On a role's menu: its colour, as #rrggbb",
        }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem { menu: MENU_ROLE, id: COLOR, label: "Copy Role Color", flags: 0, icon: MENU_ICON_COPY }])
    }
}

export_plugin! {
    type: BetterRoleContext,
    id: "protonncord.better-role-context",
    name: "BetterRoleContext",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_without_a_colour_copies_nothing() {
        let role = |name: Option<&str>, color: Option<&str>| ClickedRole {
            id: 2,
            guild_id: Some(1),
            name: name.map(str::to_owned),
            color: color.map(str::to_owned),
        };
        assert_eq!(color(&role(Some("Mods"), Some("#e91e63"))), Ok("#e91e63"));
        assert_eq!(color(&role(Some("Mods"), None)), Err("the role has no colour"));
        assert_eq!(color(&role(None, None)), Err("Phoenix has not loaded the role"));
    }
}
