//! PermissionsViewer: a server's menu gets **Server Permissions**, every
//! role with what it allows, and a user's menu gets **Permissions**, what
//! they may do in the server open now and which roles allow each. Read from
//! Phoenix's client state; channel overwrites are not counted.

use protoncord_phoenix_api::{
    Dialog, Host, LogLevel, MENU_GUILD, MENU_ICON_DETAILS, MENU_USER, MenuItem, NOT_FOUND, Plugin, SettingsItem, Status,
    export_plugin,
};
use protonncord_plugin_kit::{
    clicked_id,
    header::Role,
    servers::{self, ADMINISTRATOR, Guild, Member, PERMISSIONS},
};

const SERVER_ITEM: &str = "server-permissions";
const USER_ITEM: &str = "user-permissions";

fn role_name(guild: &Guild, role: &Role) -> String {
    if role.id == guild.id { "@everyone".to_owned() } else { role.name.clone() }
}

/// What each role allows, highest first, `@everyone` last.
fn server(guild: &Guild) -> String {
    let mut lines = vec![format!("Roles of **{}**, highest first. Channel overwrites are not counted.", guild.name), String::new()];
    let everyone = guild.roles.iter().filter(|role| role.id == guild.id);
    for role in guild.roles().chain(everyone) {
        let allowed = if role.permissions & ADMINISTRATOR != 0 {
            "Administrator: every permission".to_owned()
        } else {
            let names = servers::permission_names(role.permissions);
            if names.is_empty() { "nothing".to_owned() } else { names.join(", ") }
        };
        lines.push(format!("**{}**: {allowed}", role_name(guild, role)));
    }
    lines.join("\n")
}

/// What a member may do in the server, and which roles allow each.
fn member(guild: &Guild, member: &Member) -> String {
    let roles: Vec<&Role> = member.roles.iter().filter_map(|id| guild.roles.iter().find(|role| role.id == *id)).collect();
    let mut lines = vec![format!("In **{}**. Channel overwrites are not counted.", guild.name)];
    let names: Vec<&str> = roles.iter().map(|role| role.name.as_str()).collect();
    lines.push(if names.is_empty() { "Roles: none".to_owned() } else { format!("Roles: {}", names.join(", ")) });
    if member.owner {
        lines.push("Every permission: they own the server.".to_owned());
    } else if let Some(admin) = roles.iter().find(|role| role.permissions & ADMINISTRATOR != 0) {
        lines.push(format!("Every permission: Administrator, from {}.", admin.name));
    }
    lines.push(String::new());
    let everyone = guild.everyone();
    for (bit, name) in PERMISSIONS {
        let bit = 1u64 << bit;
        if member.permissions & bit == 0 {
            continue;
        }
        let mut from: Vec<&str> = Vec::new();
        if everyone & bit != 0 {
            from.push("@everyone");
        }
        from.extend(roles.iter().filter(|role| role.permissions & bit != 0).map(|role| role.name.as_str()));
        lines.push(format!("**{name}**: {}", from.join(", ")));
    }
    if member.permissions == 0 {
        lines.push("No permissions.".to_owned());
    }
    lines.join("\n")
}

fn window(host: Host, title: &str, body: &str) -> Result<(), Status> {
    host.desktop()?.show(&Dialog { title, body, markdown: true, buttons: &[], image: None, active: None })?;
    Ok(())
}

fn show_server(host: Host, id: u64) -> Result<(), Status> {
    let guild = servers::guild(&host.channels()?.guild(id)?).ok_or(protoncord_phoenix_api::ERROR)?;
    host.log(LogLevel::INFO, &format!("showing a server's permissions ({} roles)", guild.roles.len()));
    window(host, "Server permissions", &server(&guild))
}

fn show_user(host: Host, user: u64) -> Result<(), Status> {
    let channels = host.channels()?;
    let open = host.navigation()?.current()?;
    let guild = open.and_then(|channel| channels.channel(channel).ok()).and_then(|found| servers::channel_guild(&found));
    let Some(guild) = guild else {
        return window(host, "Permissions", "Open one of a server's channels to see someone's permissions there.");
    };
    let guild = servers::guild(&channels.guild(guild)?).ok_or(protoncord_phoenix_api::ERROR)?;
    match channels.member(guild.id, user) {
        Ok(found) => {
            let found = servers::member(&found).ok_or(protoncord_phoenix_api::ERROR)?;
            host.log(LogLevel::INFO, &format!("showing a member's permissions ({} roles)", found.roles.len()));
            window(host, "Permissions", &member(&guild, &found))
        }
        Err(NOT_FOUND) => window(host, "Permissions", &format!("Discord has not sent their roles in **{}** yet.", guild.name)),
        Err(status) => Err(status),
    }
}

struct PermissionsViewer {
    host: Host,
}

impl Plugin for PermissionsViewer {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("PermissionsViewer", "Shows what roles allow, and which roles give someone each permission.")?;
        settings.set_items(&[
            SettingsItem::Text { title: "Server Permissions", subtitle: "On a server's menu: every role and what it allows" },
            SettingsItem::Text { title: "Permissions", subtitle: "On someone's menu: what they may do in the server open now" },
        ])?;
        let host = self.host;
        let menus = host.menus()?;
        menus.set_handler(move |click| {
            let shown = match click.item {
                SERVER_ITEM => clicked_id(click.target, "guild").map(|guild| show_server(host, guild)),
                USER_ITEM => clicked_id(click.target, "user").map(|user| show_user(host, user)),
                _ => None,
            };
            if let Some(Err(status)) = shown {
                host.log(LogLevel::WARN, &format!("could not show the permissions: {status}"));
            }
        })?;
        menus.set_items(&[
            MenuItem { menu: MENU_GUILD, id: SERVER_ITEM, label: "Server Permissions", flags: 0, icon: MENU_ICON_DETAILS },
            MenuItem { menu: MENU_USER, id: USER_ITEM, label: "Permissions", flags: 0, icon: MENU_ICON_DETAILS },
        ])
    }
}

export_plugin! {
    type: PermissionsViewer,
    id: "protonncord.permissions-viewer",
    name: "PermissionsViewer",
    version: "0.1.0",
    capabilities: ["menus", "channels", "navigation", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guild() -> Guild {
        servers::guild(
            r#"{"id": "9", "name": "Tea Room", "roles": [
                {"id": "5", "name": "Mods", "position": 2, "permissions": "8"},
                {"id": "6", "name": "Helpers", "position": 1, "permissions": "3072"},
                {"id": "7", "name": "Quiet", "position": 1, "permissions": "0"},
                {"id": "9", "name": "@everyone", "position": 0, "permissions": "1024"}]}"#,
        )
        .unwrap()
    }

    #[test]
    fn a_server_lists_what_each_role_allows() {
        assert_eq!(
            server(&guild()),
            "Roles of **Tea Room**, highest first. Channel overwrites are not counted.\n\n\
             **Mods**: Administrator: every permission\n**Helpers**: View Channels, Send Messages\n\
             **Quiet**: nothing\n**@everyone**: View Channels"
        );
    }

    #[test]
    fn a_member_sees_which_roles_allow_each_permission() {
        let helper = Member { owner: false, roles: vec![6], permissions: 3072 };
        assert_eq!(
            member(&guild(), &helper),
            "In **Tea Room**. Channel overwrites are not counted.\nRoles: Helpers\n\n\
             **View Channels**: @everyone, Helpers\n**Send Messages**: Helpers"
        );
        let admin = Member { owner: false, roles: vec![5], permissions: 1032 };
        assert!(member(&guild(), &admin).contains("Every permission: Administrator, from Mods."));
        let owner = Member { owner: true, roles: vec![], permissions: 1024 };
        assert!(member(&guild(), &owner).contains("Roles: none\nEvery permission: they own the server."));
    }
}
