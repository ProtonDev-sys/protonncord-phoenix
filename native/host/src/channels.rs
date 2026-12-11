//! `protoncord.channels`: servers, their roles, members' roles and which
//! server a channel is in, as Phoenix's client state holds them
//! (`members.rs` reads it), with the names the host learned from
//! dispatches (`events.rs`, `member_lists.rs`). Nothing is asked of
//! Discord, so a plugin is told only what Discord already sent Phoenix.

use crate::members::{self, Role};
use protoncord_phoenix_api::{NAMED_CHANNEL, NAMED_USER};
use serde_json::{Value, json};

/// Whether this build's client state could be read.
pub(crate) fn available() -> Result<(), String> {
    crate::tweaks::status(members::TWEAK.title)
}

/// Starts learning what the interface tells: names from every dispatch,
/// and members and their counts from the member lists.
pub(crate) fn learn() {
    crate::events::learn_names();
    crate::member_lists::watch();
}

fn role_json(role: &Role) -> Value {
    json!({
        "id": role.id.to_string(),
        "name": role.name,
        "color": (role.color != 0).then(|| format!("#{:06x}", role.color)),
        "position": role.position,
        "permissions": role.permissions.to_string(),
        "hoist": role.hoist,
        "managed": role.managed,
        "mentionable": role.mentionable,
    })
}

/// The name the host knows for a user in a server: from the server's
/// member list or chat, else from the account's lists.
fn user_name(guild: u64, user: u64) -> Option<String> {
    crate::member_lists::name_of(guild, user).or_else(|| {
        let found: Value = serde_json::from_str(&crate::events::lookup(NAMED_USER, user)?).ok()?;
        found["name"].as_str().filter(|name| !name.is_empty()).map(str::to_owned)
    })
}

fn guild_value(guild: &members::Guild, owner_name: Option<String>, counts: Option<(u64, u64)>) -> Value {
    json!({
        "id": guild.id.to_string(),
        "name": guild.name,
        "owner_id": (guild.owner != 0).then(|| guild.owner.to_string()),
        "owner_name": owner_name,
        "icon": guild.icon,
        "description": guild.description,
        "vanity_url_code": guild.vanity_url_code,
        "premium_tier": guild.premium_tier,
        "premium_subscription_count": guild.premium_subscription_count,
        "verification_level": guild.verification_level,
        "roles": guild.roles.iter().map(role_json).collect::<Vec<_>>(),
        "members_loaded": guild.members_loaded,
        "member_count": counts.map(|(members, _)| members),
        "online_count": counts.map(|(_, online)| online),
    })
}

/// A server as the interface describes it.
pub(crate) fn guild(id: u64) -> Option<String> {
    let guild = crate::events::from_stores(|store| members::guild(store, id))?;
    let owner_name = user_name(id, guild.owner);
    Some(guild_value(&guild, owner_name, crate::member_lists::counts_of(id)).to_string())
}

fn member_value(author: &members::Author) -> Option<Value> {
    let member = author.member.as_ref()?;
    Some(json!({
        "owner": author.owner,
        "roles": member.roles.iter().map(|role| role.id.to_string()).collect::<Vec<_>>(),
        "permissions": member.permissions.to_string(),
    }))
}

/// A member's roles and permissions in a server, once Phoenix has loaded
/// the member.
pub(crate) fn member(guild: u64, user: u64) -> Option<String> {
    let author = members::author(guild, user)?;
    member_value(&author).map(|value| value.to_string())
}

/// Every server Phoenix holds.
pub(crate) fn guilds() -> String {
    // Each signed-in account's servers, each once.
    let mut found: Vec<(u64, String)> = Vec::new();
    for (id, name) in crate::events::stores().flat_map(members::guilds) {
        if !found.iter().any(|(known, _)| *known == id) {
            found.push((id, name));
        }
    }
    Value::Array(found.into_iter().map(|(id, name)| json!({"id": id.to_string(), "name": name})).collect()).to_string()
}

fn channel_value(id: u64, guild: Option<u64>, known: Option<&Value>) -> Value {
    let guild = guild.or_else(|| known?["guild"].as_str()?.parse().ok()).filter(|&guild| guild != 0);
    json!({
        "id": id.to_string(),
        "guild_id": guild.map(|guild| guild.to_string()),
        "name": known.and_then(|known| known["name"].as_str()),
        "type": known.and_then(|known| known["type"].as_i64()),
    })
}

/// Whether `channel` is in a server (a text or voice channel, a thread, a
/// forum post) rather than a DM or group DM: by its type where the host
/// learned it, else by Phoenix's map of channels to servers, which holds
/// every server channel Phoenix has. A channel nothing is known of is not.
pub(crate) fn in_server(channel: u64) -> bool {
    /// Discord's channel types for a DM and a group DM.
    const DM: i64 = 1;
    const GROUP_DM: i64 = 3;
    if let Some(kind) = crate::events::channel_kind(channel) {
        return !matches!(kind, DM | GROUP_DM);
    }
    members::server_of(channel).or_else(|| crate::member_lists::guild_of(channel)).is_some()
}

/// A channel and its server.
pub(crate) fn channel(id: u64) -> Option<String> {
    if id == 0 {
        return None;
    }
    let guild = members::server_of(id).or_else(|| crate::member_lists::guild_of(id));
    let known: Option<Value> = crate::events::lookup(NAMED_CHANNEL, id).and_then(|text| serde_json::from_str(&text).ok());
    if guild.is_none() && known.is_none() {
        return None;
    }
    Some(channel_value(id, guild, known.as_ref()).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(id: u64, name: &str, position: i32, permissions: u64) -> Role {
        Role { id, name: name.into(), color: 0xe91e63, position, permissions, hoist: true, managed: false, mentionable: false }
    }

    #[test]
    fn a_server_becomes_the_interfaces_json() {
        let guild = members::Guild {
            id: 9,
            name: "Tea Room".into(),
            owner: 4,
            icon: Some("abc".into()),
            premium_tier: Some(1),
            premium_subscription_count: Some(3),
            verification_level: Some(2),
            roles: vec![role(5, "Mods", 2, 8), role(9, "@everyone", 0, 1024)],
            members_loaded: 7,
            ..Default::default()
        };
        let value = guild_value(&guild, Some("Ann".into()), Some((40, 12)));
        assert_eq!(value["id"], "9");
        assert_eq!(value["owner_id"], "4");
        assert_eq!(value["owner_name"], "Ann");
        assert_eq!(value["description"], Value::Null);
        assert_eq!(value["roles"][0]["name"], "Mods");
        assert_eq!(value["roles"][0]["color"], "#e91e63");
        assert_eq!(value["roles"][1]["permissions"], "1024");
        assert_eq!((value["member_count"].as_u64(), value["online_count"].as_u64()), (Some(40), Some(12)));
        let unknown = guild_value(&guild, None, None);
        assert_eq!(unknown["member_count"], Value::Null);
    }

    #[test]
    fn a_member_is_their_role_ids_and_permissions() {
        let author = members::Author {
            owner: false,
            member: Some(members::Member { roles: vec![role(5, "Mods", 2, 8)], permissions: 1032 }),
        };
        assert_eq!(member_value(&author).unwrap(), json!({"owner": false, "roles": ["5"], "permissions": "1032"}));
        assert_eq!(member_value(&members::Author { owner: true, member: None }), None);
    }

    #[test]
    fn a_channel_names_its_server() {
        let known = json!({"id": "3", "name": "general", "type": 0, "guild": "9"});
        assert_eq!(channel_value(3, None, Some(&known)), json!({"id": "3", "guild_id": "9", "name": "general", "type": 0}));
        assert_eq!(channel_value(3, Some(8), None), json!({"id": "3", "guild_id": "8", "name": null, "type": null}));
        let dm = json!({"id": "3", "name": "Ann", "type": 1, "guild": null});
        assert_eq!(channel_value(3, None, Some(&dm))["guild_id"], Value::Null);
    }
}
