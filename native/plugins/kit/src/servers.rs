//! Reading what `protoncord.channels` says of servers, members and
//! channels, and naming Discord's permissions.

use crate::header::{Role, role};
use serde_json::Value;

/// A server, as `protoncord.channels` describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guild {
    pub id: u64,
    pub name: String,
    pub owner_id: u64,
    /// The owner's name, when the host knows it.
    pub owner_name: Option<String>,
    pub icon: Option<String>,
    pub description: Option<String>,
    pub vanity_url_code: Option<String>,
    pub premium_tier: Option<u64>,
    pub premium_subscription_count: Option<u64>,
    pub verification_level: Option<u64>,
    /// Every role, `@everyone` (whose ID is the server's) included, highest
    /// first.
    pub roles: Vec<Role>,
    /// How many members Phoenix has loaded.
    pub members_loaded: u64,
    /// The server's member and online counts, when Discord sent its member
    /// list.
    pub member_count: Option<u64>,
    pub online_count: Option<u64>,
}

impl Guild {
    /// `@everyone`'s permissions.
    pub fn everyone(&self) -> u64 {
        self.roles.iter().find(|role| role.id == self.id).map_or(0, |role| role.permissions)
    }

    /// The roles other than `@everyone`, highest first.
    pub fn roles(&self) -> impl Iterator<Item = &Role> {
        self.roles.iter().filter(|role| role.id != self.id)
    }
}

/// A member of a server: whether they own it, their role IDs, highest
/// first, and their permissions (`@everyone`'s and their roles').
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    pub owner: bool,
    pub roles: Vec<u64>,
    pub permissions: u64,
}

fn id(value: &Value) -> u64 {
    value.as_str().and_then(|text| text.parse().ok()).unwrap_or(0)
}

fn text(value: &Value) -> Option<String> {
    value.as_str().filter(|text| !text.is_empty()).map(str::to_owned)
}

/// Reads `protoncord.channels`' `guild`.
pub fn guild(json: &str) -> Option<Guild> {
    let value: Value = serde_json::from_str(json).ok()?;
    let guild = id(&value["id"]);
    (guild != 0).then_some(())?;
    Some(Guild {
        id: guild,
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        owner_id: id(&value["owner_id"]),
        owner_name: text(&value["owner_name"]),
        icon: text(&value["icon"]),
        description: text(&value["description"]),
        vanity_url_code: text(&value["vanity_url_code"]),
        premium_tier: value["premium_tier"].as_u64(),
        premium_subscription_count: value["premium_subscription_count"].as_u64(),
        verification_level: value["verification_level"].as_u64(),
        roles: value["roles"].as_array().into_iter().flatten().map(role).collect(),
        members_loaded: value["members_loaded"].as_u64().unwrap_or(0),
        member_count: value["member_count"].as_u64(),
        online_count: value["online_count"].as_u64(),
    })
}

/// Reads `protoncord.channels`' `member`.
pub fn member(json: &str) -> Option<Member> {
    let value: Value = serde_json::from_str(json).ok()?;
    Some(Member {
        owner: value["owner"].as_bool().unwrap_or(false),
        roles: value["roles"].as_array()?.iter().map(id).filter(|&role| role != 0).collect(),
        permissions: id(&value["permissions"]),
    })
}

/// The server a channel is in, from `protoncord.channels`' `channel`.
pub fn channel_guild(json: &str) -> Option<u64> {
    let value: Value = serde_json::from_str(json).ok()?;
    Some(id(&value["guild_id"])).filter(|&guild| guild != 0)
}

/// Discord's permissions, by bit, as its settings name them.
pub const PERMISSIONS: &[(u32, &str)] = &[
    (3, "Administrator"),
    (10, "View Channels"),
    (4, "Manage Channels"),
    (28, "Manage Roles"),
    (43, "Create Expressions"),
    (30, "Manage Expressions"),
    (7, "View Audit Log"),
    (19, "View Server Insights"),
    (29, "Manage Webhooks"),
    (5, "Manage Server"),
    (0, "Create Invite"),
    (26, "Change Nickname"),
    (27, "Manage Nicknames"),
    (1, "Kick Members"),
    (2, "Ban Members"),
    (40, "Timeout Members"),
    (11, "Send Messages"),
    (38, "Send Messages in Threads"),
    (35, "Create Public Threads"),
    (36, "Create Private Threads"),
    (14, "Embed Links"),
    (15, "Attach Files"),
    (6, "Add Reactions"),
    (18, "Use External Emojis"),
    (37, "Use External Stickers"),
    (17, "Mention @everyone, @here and All Roles"),
    (13, "Manage Messages"),
    (51, "Pin Messages"),
    (52, "Bypass Slowmode"),
    (34, "Manage Threads"),
    (16, "Read Message History"),
    (12, "Send Text-to-Speech Messages"),
    (46, "Send Voice Messages"),
    (49, "Create Polls"),
    (20, "Connect"),
    (21, "Speak"),
    (9, "Video"),
    (42, "Use Soundboard"),
    (45, "Use External Sounds"),
    (25, "Use Voice Activity"),
    (8, "Priority Speaker"),
    (22, "Mute Members"),
    (23, "Deafen Members"),
    (24, "Move Members"),
    (39, "Use Activities"),
    (31, "Use Application Commands"),
    (50, "Use External Apps"),
    (32, "Request to Speak"),
    (44, "Create Events"),
    (33, "Manage Events"),
    (41, "View Creator Monetization Analytics"),
];

/// Discord's administrator bit.
pub const ADMINISTRATOR: u64 = 1 << 3;

/// The names of the permissions in `bits`, in the order Discord's settings
/// list them. Bits Discord has not named are left out.
pub fn permission_names(bits: u64) -> Vec<&'static str> {
    PERMISSIONS.iter().filter(|(bit, _)| bits & (1 << bit) != 0).map(|(_, name)| *name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_reads_from_its_json() {
        let json = r##"{"id": "9", "name": "Tea Room", "owner_id": "4", "owner_name": "Ann", "icon": null,
            "description": "", "vanity_url_code": "tea", "premium_tier": 1, "premium_subscription_count": 3,
            "verification_level": 2, "members_loaded": 7, "member_count": 40, "online_count": null,
            "roles": [{"id": "5", "name": "Mods", "color": "#e91e63", "position": 2, "permissions": "8"},
                      {"id": "9", "name": "@everyone", "color": null, "position": 0, "permissions": "1024"}]}"##;
        let guild = guild(json).unwrap();
        assert_eq!((guild.id, guild.owner_id, guild.owner_name.as_deref()), (9, 4, Some("Ann")));
        assert_eq!((guild.description.as_deref(), guild.vanity_url_code.as_deref()), (None, Some("tea")));
        assert_eq!((guild.member_count, guild.online_count), (Some(40), None));
        assert_eq!(guild.everyone(), 1024);
        assert_eq!(guild.roles().map(|role| role.name.as_str()).collect::<Vec<_>>(), ["Mods"]);
        assert_eq!(guild.roles[0].color, Some(0xe91e63));
        assert!(super::guild("{}").is_none());
    }

    #[test]
    fn a_member_and_a_channel_read_from_their_json() {
        let member = member(r#"{"owner": true, "roles": ["5", "6"], "permissions": "1032"}"#).unwrap();
        assert_eq!(member, Member { owner: true, roles: vec![5, 6], permissions: 1032 });
        assert_eq!(channel_guild(r#"{"id": "3", "guild_id": "9"}"#), Some(9));
        assert_eq!(channel_guild(r#"{"id": "3", "guild_id": null}"#), None);
    }

    #[test]
    fn permissions_are_named_in_discords_order() {
        assert_eq!(permission_names(ADMINISTRATOR | 1 << 10 | 1 << 11), ["Administrator", "View Channels", "Send Messages"]);
        assert!(permission_names(1 << 60).is_empty());
        let mut bits: Vec<u32> = PERMISSIONS.iter().map(|(bit, _)| *bit).collect();
        bits.sort_unstable();
        bits.dedup();
        assert_eq!(bits.len(), PERMISSIONS.len());
    }
}
