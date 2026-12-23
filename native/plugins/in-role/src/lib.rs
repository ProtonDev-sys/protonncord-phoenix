//! InRole: a server role's menu gets View Members in Role, which lists the
//! members who have the role, of those Phoenix has loaded: the member list
//! of the channels you open, and people who wrote or typed.

use protoncord_phoenix_api::{
    Dialog, Host, LogLevel, MENU_ICON_DETAILS, MENU_ROLE, MenuClick, MenuItem, Menus, Plugin, Status,
    export_plugin,
};
use protonncord_plugin_kit::{ClickedRole, clicked_role, serde_json::Value, snowflake};

const ITEM: &str = "view-members-in-role";

/// The names of the members in `members` (the actions interface's JSON)
/// who have `role`, sorted; those without a known name last, by their ID.
fn in_role(members: &str, role: u64) -> Vec<String> {
    let Ok(Value::Array(members)) = protonncord_plugin_kit::serde_json::from_str::<Value>(members) else { return Vec::new() };
    let mut names: Vec<(bool, String)> = members
        .iter()
        .filter(|member| member["roles"].as_array().is_some_and(|roles| roles.iter().any(|id| snowflake(id) == role)))
        .filter_map(|member| match member["name"].as_str() {
            Some(name) if !name.is_empty() => Some((false, name.to_owned())),
            _ => Some((true, format!("ID {}", member["id"].as_str()?))),
        })
        .collect();
    names.sort_by_cached_key(|(unnamed, name)| (*unnamed, name.to_lowercase()));
    names.into_iter().map(|(_, name)| name).collect()
}

/// The window's title and text.
fn window(role: &ClickedRole, names: &[String]) -> (String, String) {
    let title = match &role.name {
        Some(name) => format!("Members in {name}"),
        None => "Members in the role".to_owned(),
    };
    // The host's list has everyone but the account itself.
    let known = "Only members Discord has loaded are listed, and not you. Opening the server's channels loads more.";
    let body = match names.len() {
        0 => format!("No one has this role.\n\n{known}"),
        1 => format!("1 member has this role.\n\n{}\n\n{known}", names[0]),
        count => format!("{count} members have this role.\n\n{}\n\n{known}", names.join("\n")),
    };
    (title, body)
}

fn view(host: Host, click: &MenuClick<'_>) -> Result<(), Status> {
    if click.item != ITEM {
        return Ok(());
    }
    let Some(role) = clicked_role(click.target) else { return Ok(()) };
    let (title, body) = match role.guild_id {
        Some(guild) => {
            match host.actions().and_then(|actions| actions.members(guild)) {
                Ok(members) => {
                    let names = in_role(&members, role.id);
                    host.log(LogLevel::INFO, &format!("listed {} members in a role", names.len()));
                    window(&role, &names)
                }
                Err(status) => {
                    host.log(LogLevel::WARN, &format!("could not read the server's members: {status}"));
                    ("Members in the role".into(), "The server's members could not be read.".into())
                }
            }
        }
        None => {
            host.log(LogLevel::WARN, "the role's server is not loaded");
            ("Members in the role".into(), "Discord has not loaded this role's server.".into())
        }
    };
    host.desktop()?.show(&Dialog { title: &title, body: &body, markdown: false, buttons: &[], image: None, active: None })?;
    Ok(())
}

struct InRole {
    host: Host,
    menus: Menus,
}

impl Plugin for InRole {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("InRole", "See who has a role from its menu.")?;
        let host = self.host;
        self.menus.set_handler(move |click| {
            if let Err(status) = view(host, click) {
                host.log(LogLevel::WARN, &format!("could not list the role's members: {status}"));
            }
        })?;
        self.menus.set_items(&[MenuItem { menu: MENU_ROLE, id: ITEM, label: "View Members in Role", flags: 0, icon: MENU_ICON_DETAILS }])
    }
}

export_plugin! {
    type: InRole,
    id: "protonncord.in-role",
    name: "InRole",
    version: "0.1.0",
    capabilities: ["menus", "actions", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_members_with_the_role_are_listed_by_name() {
        let members = r#"[
            {"id": "1", "name": "bob", "bot": false, "roles": ["5", "6"]},
            {"id": "2", "name": "Ann", "bot": false, "roles": ["5"]},
            {"id": "3", "name": "cy", "bot": true, "roles": []},
            {"id": "4", "name": "dee", "bot": false},
            {"id": "9", "name": "", "bot": true, "roles": ["5"]},
            {"id": "8", "name": "zoe", "bot": false, "roles": ["5"]}
        ]"#;
        assert_eq!(in_role(members, 5), ["Ann", "bob", "zoe", "ID 9"]);
        assert_eq!(in_role(members, 6), ["bob"]);
        assert!(in_role(members, 7).is_empty());
        assert!(in_role("not json", 5).is_empty());
    }

    #[test]
    fn the_window_names_the_role_and_counts_its_members() {
        let role = ClickedRole { id: 5, guild_id: Some(1), name: Some("Mods".into()), color: None };
        let (title, body) = window(&role, &["Ann".into(), "bob".into()]);
        assert_eq!(title, "Members in Mods");
        assert!(body.starts_with("2 members have this role.\n\nAnn\nbob\n\n"));
        let (title, body) = window(&ClickedRole { name: None, ..role }, &[]);
        assert_eq!(title, "Members in the role");
        assert!(body.starts_with("No one has this role.\n\n"));
    }
}
