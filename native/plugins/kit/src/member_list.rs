//! Reading the member a member list decorator is given
//! (`protoncord.member_list`). Its answer is a
//! [`Decoration`](crate::header::Decoration) whose time is ignored.

use crate::header::{Role, id, parse_color, role};
use serde_json::Value;

/// A member whose row in the member list is about to be drawn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    pub guild: u64,
    /// The channel whose member list it is.
    pub channel: u64,
    /// The member's user ID.
    pub id: u64,
    /// The name the row shows, as decorators before this one left it.
    pub name: String,
    /// The name's colour, `0xRRGGBB`, if it has one.
    pub color: Option<u32>,
    /// `online`, `idle`, `dnd` or `offline`, as the row shows it.
    pub status: String,
    pub bot: bool,
    /// Whether the member owns the server.
    pub owner: bool,
    /// Their roles, highest first, `@everyone` left out; `None` while
    /// Phoenix has not loaded the member.
    pub roles: Option<Vec<Role>>,
    /// Their server-wide permissions; `None` when `roles` is.
    pub permissions: Option<u64>,
    /// Their presence as Discord last sent it, if it has since the plugin
    /// started decorating.
    pub presence: Option<Presence>,
    /// When their timeout ends, as Discord writes it (ISO 8601), if they
    /// have one.
    pub timeout_until: Option<String>,
}

/// What Discord says a person is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Presence {
    pub status: String,
    /// `(device, status)` for each kind of device they are on: `desktop`,
    /// `mobile`, `web` or `embedded`.
    pub client_status: Vec<(String, String)>,
    /// Their activities: `type`, `name`, `details`, `state` and the rest as
    /// Discord sends them.
    pub activities: Vec<Value>,
}

/// The member a decorator was given.
pub fn listed(json: &str) -> Option<Listed> {
    let value: Value = serde_json::from_str(json).ok()?;
    let presence = value["presence"].as_object().map(|presence| Presence {
        status: presence.get("status").and_then(Value::as_str).unwrap_or("offline").to_owned(),
        client_status: presence
            .get("client_status")
            .and_then(Value::as_object)
            .map(|devices| {
                devices
                    .iter()
                    .filter_map(|(device, status)| Some((device.clone(), status.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default(),
        activities: presence.get("activities").and_then(Value::as_array).cloned().unwrap_or_default(),
    });
    Some(Listed {
        guild: id(&value["guild_id"]),
        channel: id(&value["channel_id"]),
        id: id(&value["id"]),
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        color: value["color"].as_str().and_then(parse_color),
        status: value["status"].as_str().unwrap_or("unknown").to_owned(),
        bot: value["bot"].as_bool().unwrap_or(false),
        owner: value["owner"].as_bool().unwrap_or(false),
        roles: value["roles"].as_array().map(|roles| roles.iter().map(role).collect()),
        permissions: (!value["permissions"].is_null()).then(|| id(&value["permissions"])),
        presence,
        timeout_until: value["communication_disabled_until"].as_str().map(str::to_owned),
    })
}

/// An ISO 8601 time as Discord writes it (`2024-10-27T03:33:20.123+00:00`)
/// in milliseconds since 1970.
pub fn iso_millis(text: &str) -> Option<i64> {
    let text = text.trim();
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if text.get(4..5) != Some("-") || text.get(10..11).is_none_or(|t| t != "T" && t != " ") {
        return None;
    }
    let mut rest = &text[19..];
    let mut millis = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        let part = &fraction[..digits.min(3)];
        millis = part.parse::<i64>().unwrap_or(0) * 10_i64.pow(3 - part.len() as u32);
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "" | "Z" => 0,
        zone => {
            let sign = match zone.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let hours: i64 = zone.get(1..3)?.parse().ok()?;
            let minutes: i64 = zone.get(4..6).or_else(|| zone.get(3..5))?.parse().ok()?;
            sign * (hours * 60 + minutes)
        }
    };
    // Days from civil, Howard Hinnant's algorithm.
    let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute - offset) * 60_000 + second * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_member_is_read() {
        let json = r##"{"guild_id":"9","channel_id":"8","id":"7","name":"Some One","color":"#ff8000","status":"idle","bot":false,"owner":true,
            "roles":[{"id":"12","name":"Mods","color":null,"position":3,"permissions":"8192","hoist":true,"managed":false,"mentionable":true}],
            "permissions":"8192","presence":{"status":"idle","client_status":{"mobile":"idle","desktop":"online"},"activities":[{"type":2,"name":"Spotify"}]},
            "communication_disabled_until":"2030-01-01T00:00:00+00:00"}"##;
        let listed = listed(json).unwrap();
        assert_eq!((listed.guild, listed.channel, listed.id), (9, 8, 7));
        assert_eq!((listed.name.as_str(), listed.color, listed.status.as_str()), ("Some One", Some(0xff8000), "idle"));
        assert!(listed.owner && !listed.bot);
        assert_eq!(listed.roles.unwrap()[0].name, "Mods");
        assert_eq!(listed.permissions, Some(8192));
        let presence = listed.presence.unwrap();
        assert_eq!(presence.client_status.len(), 2);
        assert!(presence.client_status.contains(&("mobile".into(), "idle".into())));
        assert_eq!(presence.activities[0]["name"], "Spotify");
        assert_eq!(listed.timeout_until.as_deref(), Some("2030-01-01T00:00:00+00:00"));
        let bare = super::listed(r#"{"id":"7","name":"x","roles":null,"permissions":null,"presence":null}"#).unwrap();
        assert_eq!((bare.roles, bare.permissions, bare.presence, bare.timeout_until), (None, None, None, None));
    }

    #[test]
    fn times_are_read() {
        assert_eq!(iso_millis("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(iso_millis("2024-10-27T03:33:20.123+00:00"), Some(1_730_000_000_123));
        assert_eq!(iso_millis("2024-10-27T05:33:20.5+02:00"), Some(1_730_000_000_500));
        assert_eq!(iso_millis("2024-10-27T03:33:20Z"), Some(1_730_000_000_000));
        assert_eq!(iso_millis("2024-10-27T03:33:20.123456+00:00"), Some(1_730_000_000_123));
        assert_eq!(iso_millis("soon"), None);
    }
}
