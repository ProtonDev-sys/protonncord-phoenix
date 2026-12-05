//! CopyRoleMention: a server role's menu gets Copy Role Mention, which
//! copies `<@&id>`: pasted into a message, it mentions the role.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_COPY, MENU_ROLE, MenuClick, MenuItem, Menus, Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::clicked_role;

const ITEM: &str = "copy-role-mention";

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    let Some(role) = clicked_role(click.target) else { return };
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&role.mention())) {
        Ok(()) => host.log(LogLevel::INFO, "copied a role mention"),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the mention: {status}")),
    }
}

struct CopyRoleMention {
    host: Host,
    menus: Menus,
}

impl Plugin for CopyRoleMention {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("CopyRoleMention", "Adds Copy Role Mention to a role's menu.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Copy Role Mention",
            subtitle: "On a role's menu: <@&id>, which mentions the role",
        }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem { menu: MENU_ROLE, id: ITEM, label: "Copy Role Mention", flags: 0, icon: MENU_ICON_COPY }])
    }
}

export_plugin! {
    type: CopyRoleMention,
    id: "protonncord.copy-role-mention",
    name: "CopyRoleMention",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use protonncord_plugin_kit::clicked_role;

    #[test]
    fn a_role_mention_is_its_id_after_an_ampersand() {
        let role = clicked_role(r#"{"role":{"id":"175928847299117063","guild_id":"1"}}"#).unwrap();
        assert_eq!(role.mention(), "<@&175928847299117063>");
    }
}
