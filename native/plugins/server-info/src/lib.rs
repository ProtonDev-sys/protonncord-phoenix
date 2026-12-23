//! ServerInfo: a server's menu gets **View Server Info**, a window with what
//! Phoenix knows of the server: when it was made, its owner, members,
//! roles, boosts and more, with a button that copies it.

use protoncord_phoenix_api::{
    Dialog, DialogOutcome, Host, LogLevel, MENU_GUILD, MENU_ICON_DETAILS, MenuItem, NOT_FOUND, Plugin, Status,
    export_plugin,
};
use protonncord_plugin_kit::{clicked_id, header::Moment, servers, snowflake_millis};

const ITEM: &str = "server-info";
const TITLE: &str = "Server info";
const DESCRIPTION: &str = "Shows a server's owner, age, members, roles and boosts from its menu.";

/// Discord's verification levels.
fn verification(level: u64) -> &'static str {
    match level {
        0 => "None",
        1 => "Low",
        2 => "Medium",
        3 => "High",
        4 => "Highest",
        _ => "Unknown",
    }
}

/// When something with this ID was made, as a date.
fn made(id: u64) -> String {
    let moment = Moment::at(snowflake_millis(id), 0);
    format!("{:04}-{:02}-{:02}", moment.year, moment.month, moment.day)
}

/// The window's lines, which are also what the Copy button copies.
fn describe(guild: &servers::Guild) -> String {
    let mut lines = vec![guild.name.clone(), format!("ID: {}", guild.id), format!("Created: {}", made(guild.id))];
    if guild.owner_id != 0 {
        lines.push(match &guild.owner_name {
            Some(name) => format!("Owner: {name} ({})", guild.owner_id),
            None => format!("Owner ID: {}", guild.owner_id),
        });
    }
    lines.push(match (guild.member_count, guild.online_count) {
        (Some(members), Some(online)) => format!("Members: {members}, {online} online"),
        (Some(members), None) => format!("Members: {members}"),
        _ => format!("Members: at least {}", guild.members_loaded),
    });
    lines.push(format!("Roles: {}", guild.roles().count()));
    if let Some(boosts) = guild.premium_subscription_count {
        lines.push(format!("Boosts: {boosts} (level {})", guild.premium_tier.unwrap_or(0)));
    }
    if let Some(level) = guild.verification_level {
        lines.push(format!("Verification: {}", verification(level)));
    }
    if let Some(vanity) = &guild.vanity_url_code {
        lines.push(format!("Invite link: discord.gg/{vanity}"));
    }
    if let Some(description) = &guild.description {
        lines.push(format!("Description: {description}"));
    }
    lines.join("\n")
}

fn show(host: Host, guild: u64) -> Result<(), Status> {
    let desktop = host.desktop()?;
    let tell = |body: &str, buttons: &[&str]| {
        desktop.show(&Dialog { title: TITLE, body, markdown: false, buttons, image: None, active: None })
    };
    let found = match host.channels()?.guild(guild) {
        Ok(found) => servers::guild(&found),
        Err(NOT_FOUND) => {
            tell("Discord has not loaded this server yet.", &[])?;
            return Ok(());
        }
        Err(status) => {
            host.log(LogLevel::WARN, &format!("could not read the server's info: {status}"));
            None
        }
    };
    let Some(guild) = found else {
        tell("The server's info could not be read.", &[])?;
        return Ok(());
    };
    let body = describe(&guild);
    host.log(LogLevel::INFO, &format!("showing a server's info ({} roles)", guild.roles().count()));
    if tell(&body, &["Copy"])? == DialogOutcome::Button(0) {
        desktop.set_clipboard_text(&body)?;
        host.log(LogLevel::INFO, "copied a server's info");
    }
    Ok(())
}

struct ServerInfo {
    host: Host,
}

impl Plugin for ServerInfo {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("ServerInfo", DESCRIPTION)?;
        let host = self.host;
        let menus = host.menus()?;
        menus.set_handler(move |click| {
            if click.item != ITEM {
                return;
            }
            let Some(guild) = clicked_id(click.target, "guild") else { return };
            if let Err(status) = show(host, guild) {
                host.log(LogLevel::WARN, &format!("could not show the server's info: {status}"));
            }
        })?;
        menus.set_items(&[MenuItem { menu: MENU_GUILD, id: ITEM, label: "View Server Info", flags: 0, icon: MENU_ICON_DETAILS }])
    }
}

export_plugin! {
    type: ServerInfo,
    id: "protonncord.server-info",
    name: "ServerInfo",
    version: "0.1.0",
    capabilities: ["menus", "channels", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_described_in_short_lines() {
        let guild = servers::guild(
            r#"{"id": "175928847299117063", "name": "Tea Room", "owner_id": "4", "owner_name": "Ann",
                "premium_tier": 1, "premium_subscription_count": 3, "verification_level": 2, "vanity_url_code": "tea",
                "members_loaded": 7, "member_count": 40, "online_count": 12,
                "roles": [{"id": "5", "name": "Mods", "position": 1, "permissions": "8"},
                          {"id": "175928847299117063", "name": "@everyone", "position": 0, "permissions": "0"}]}"#,
        )
        .unwrap();
        assert_eq!(
            describe(&guild),
            "Tea Room\nID: 175928847299117063\nCreated: 2016-04-30\nOwner: Ann (4)\nMembers: 40, 12 online\nRoles: 1\n\
             Boosts: 3 (level 1)\nVerification: Medium\nInvite link: discord.gg/tea"
        );
    }

    #[test]
    fn without_counts_it_says_how_many_members_are_loaded() {
        let guild = servers::guild(r#"{"id": "9", "name": "A", "owner_id": "0", "members_loaded": 3, "roles": []}"#).unwrap();
        assert_eq!(describe(&guild).lines().nth(3), Some("Members: at least 3"));
    }
}
