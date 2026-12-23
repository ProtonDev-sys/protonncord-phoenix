//! PermissionsViewer: a server's menu gets **View Server Permissions**,
//! every role with what it allows, and a user's menu gets **View
//! Permissions**, what they may do in the server open now and which roles
//! allow each. Read from Phoenix's client state; what a channel overrides is
//! not counted.

use protoncord_phoenix_api::{
    Dialog, Host, LogLevel, MENU_GUILD, MENU_ICON_DETAILS, MENU_USER, MenuItem, NOT_FOUND, Plugin, Status,
    export_plugin,
};
use protonncord_plugin_kit::{
    clicked_id,
    header::Role,
    servers::{self, ADMINISTRATOR, Guild, Member, PERMISSIONS},
};

const SERVER_ITEM: &str = "server-permissions";
const USER_ITEM: &str = "user-permissions";
const DESCRIPTION: &str = "Shows what roles allow, from a server's or a person's menu.";
const SERVER_TITLE: &str = "Server permissions";
const USER_TITLE: &str = "Permissions";

/// Whether the names of the server and its roles can stand in the windows'
/// markdown, which would take the markers in them as its own.
fn marks(guild: &Guild) -> bool {
    let plain = |name: &str| !name.contains(['`', '*', '_', '~']);
    plain(&guild.name) && guild.roles.iter().all(|role| plain(&role.name))
}

fn bold(guild: &Guild, text: &str) -> String {
    if marks(guild) { format!("**{text}**") } else { text.to_owned() }
}

fn role_name(guild: &Guild, role: &Role) -> String {
    if role.id == guild.id { "@everyone".to_owned() } else { role.name.clone() }
}

/// What each role allows, highest first, `@everyone` last.
fn server(guild: &Guild) -> String {
    let everyone = guild.roles.iter().filter(|role| role.id == guild.id);
    let role = |role: &Role| {
        let allowed = if role.permissions & ADMINISTRATOR != 0 {
            "Every permission".to_owned()
        } else {
            let names = servers::permission_names(role.permissions);
            if names.is_empty() { "Nothing".to_owned() } else { names.join(", ") }
        };
        format!("{}\n{allowed}", bold(guild, &role_name(guild, role)))
    };
    guild.roles().chain(everyone).map(role).collect::<Vec<_>>().join("\n\n")
}

/// What a member may do in the server, and which roles allow each.
fn member(guild: &Guild, member: &Member) -> String {
    let roles: Vec<&Role> = member.roles.iter().filter_map(|id| guild.roles.iter().find(|role| role.id == *id)).collect();
    let mut lines = vec![format!("In {}. Channels can override these.", bold(guild, &guild.name))];
    let names: Vec<&str> = roles.iter().map(|role| role.name.as_str()).collect();
    lines.push(if names.is_empty() { "Roles: none".to_owned() } else { format!("Roles: {}", names.join(", ")) });
    lines.push(String::new());
    let admin = roles.iter().find(|role| role.permissions & ADMINISTRATOR != 0);
    if member.owner || admin.is_some() {
        lines.push(match admin {
            Some(admin) if !member.owner => format!("Every permission: Administrator, from {}.", admin.name),
            _ => "Every permission: they own the server.".to_owned(),
        });
        // No channel overrides these.
        lines[0] = format!("In {}.", bold(guild, &guild.name));
        return lines.join("\n");
    }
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
        lines.push(format!("{}: {}", bold(guild, name), from.join(", ")));
    }
    if member.permissions == 0 {
        lines.push("No permissions".to_owned());
    }
    lines.join("\n")
}

fn window(host: Host, title: &str, body: &str, markdown: bool) -> Result<(), Status> {
    host.desktop()?.show(&Dialog { title, body, markdown, buttons: &[], image: None, active: None })?;
    Ok(())
}

/// The server's roles, or what to say where they cannot be read.
fn read(host: Host, id: u64) -> Result<Guild, &'static str> {
    match host.channels().and_then(|channels| channels.guild(id)) {
        Ok(found) => servers::guild(&found).ok_or("The server's roles could not be read."),
        Err(NOT_FOUND) => Err("Discord has not loaded this server yet."),
        Err(status) => {
            host.log(LogLevel::WARN, &format!("could not read the server's roles: {status}"));
            Err("The server's roles could not be read.")
        }
    }
}

fn show_server(host: Host, id: u64) -> Result<(), Status> {
    let guild = match read(host, id) {
        Ok(guild) => guild,
        Err(why) => return window(host, SERVER_TITLE, why, false),
    };
    host.log(LogLevel::INFO, &format!("showing a server's permissions ({} roles)", guild.roles.len()));
    window(host, SERVER_TITLE, &server(&guild), marks(&guild))
}

fn show_user(host: Host, user: u64) -> Result<(), Status> {
    let channels = host.channels()?;
    let open = host.navigation()?.current()?;
    let guild = open.and_then(|channel| channels.channel(channel).ok()).and_then(|found| servers::channel_guild(&found));
    let Some(guild) = guild else {
        return window(host, USER_TITLE, "Open one of a server's channels to see someone's permissions there.", false);
    };
    let guild = match read(host, guild) {
        Ok(guild) => guild,
        Err(why) => return window(host, USER_TITLE, why, false),
    };
    let why = match channels.member(guild.id, user) {
        Ok(found) => match servers::member(&found) {
            Some(found) => {
                host.log(LogLevel::INFO, &format!("showing a member's permissions ({} roles)", found.roles.len()));
                return window(host, USER_TITLE, &member(&guild, &found), marks(&guild));
            }
            None => format!("Their roles in {} could not be read.", guild.name),
        },
        Err(NOT_FOUND) => format!("Discord has not loaded their roles in {} yet.", guild.name),
        Err(status) => {
            host.log(LogLevel::WARN, &format!("could not read a member's roles: {status}"));
            format!("Their roles in {} could not be read.", guild.name)
        }
    };
    window(host, USER_TITLE, &why, false)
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
        settings.publish_page("PermissionsViewer", DESCRIPTION)?;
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
            MenuItem { menu: MENU_GUILD, id: SERVER_ITEM, label: "View Server Permissions", flags: 0, icon: MENU_ICON_DETAILS },
            MenuItem { menu: MENU_USER, id: USER_ITEM, label: "View Permissions", flags: 0, icon: MENU_ICON_DETAILS },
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
            "**Mods**\nEvery permission\n\n**Helpers**\nView Channels, Send Messages\n\n\
             **Quiet**\nNothing\n\n**@everyone**\nView Channels"
        );
    }

    #[test]
    fn names_with_markers_in_them_are_shown_as_they_are() {
        let mut guild = guild();
        assert!(marks(&guild));
        guild.roles[1].name = "_helpers_".into();
        assert!(!marks(&guild));
        assert!(server(&guild).contains("\n\n_helpers_\nView Channels, Send Messages\n\n"));
        let helper = Member { owner: false, roles: vec![6], permissions: 3072 };
        assert!(!member(&guild, &helper).contains('*'));
    }

    #[test]
    fn a_member_sees_which_roles_allow_each_permission() {
        let helper = Member { owner: false, roles: vec![6], permissions: 3072 };
        assert_eq!(
            member(&guild(), &helper),
            "In **Tea Room**. Channels can override these.\nRoles: Helpers\n\n\
             **View Channels**: @everyone, Helpers\n**Send Messages**: Helpers"
        );
        let admin = Member { owner: false, roles: vec![5], permissions: 1032 };
        assert_eq!(member(&guild(), &admin), "In **Tea Room**.\nRoles: Mods\n\nEvery permission: Administrator, from Mods.");
        let owner = Member { owner: true, roles: vec![], permissions: 1024 };
        assert_eq!(member(&guild(), &owner), "In **Tea Room**.\nRoles: none\n\nEvery permission: they own the server.");
    }
}
