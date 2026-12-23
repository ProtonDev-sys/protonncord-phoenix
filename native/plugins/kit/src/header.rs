//! Reading the message a header decorator is given and writing its answer
//! (`protoncord.header`).

use crate::render;
use serde_json::{Value, json};

/// A message whose author line is about to be drawn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Headed {
    /// What `protoncord.render` is told about the message.
    pub message: render::Message,
    /// The name the line shows: the server nickname, display name or
    /// username, as decorators before this one left it.
    pub name: String,
    /// The time the line shows, as decorators before this one left it.
    pub time: String,
    pub pinned: bool,
    /// The nonce the sender's client gave the message, if it was a number.
    pub nonce: Option<u64>,
    /// The webhook that sent it, or 0.
    pub webhook: u64,
    /// The local time zone's offset from UTC at the message's time, in
    /// minutes.
    pub utc_offset: i32,
    /// The name's colour, `0xRRGGBB` (the first, for a gradient), if it
    /// has one: a server role's.
    pub color: Option<u32>,
    /// Whether the author owns the message's server.
    pub owner: bool,
    /// The author's roles in the message's server, highest first,
    /// `@everyone` left out. `None` outside a server, or while Phoenix has
    /// not loaded the member.
    pub roles: Option<Vec<Role>>,
    /// The author's server-wide permissions (`@everyone`'s and their
    /// roles'), as Discord's permission bits. `None` when `roles` is.
    pub permissions: Option<u64>,
}

/// A server role.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Role {
    pub id: u64,
    pub name: String,
    /// `0xRRGGBB`, if the role has a colour.
    pub color: Option<u32>,
    /// Higher is above in the server's role list.
    pub position: i32,
    pub permissions: u64,
    /// Whether members are shown apart in the member list.
    pub hoist: bool,
    /// Whether an integration (a bot, boosting) gives the role.
    pub managed: bool,
    pub mentionable: bool,
}

/// Discord's permission bits.
pub mod permission {
    pub const KICK_MEMBERS: u64 = 1 << 1;
    pub const BAN_MEMBERS: u64 = 1 << 2;
    pub const ADMINISTRATOR: u64 = 1 << 3;
    pub const MANAGE_CHANNELS: u64 = 1 << 4;
    pub const MANAGE_GUILD: u64 = 1 << 5;
    pub const MANAGE_MESSAGES: u64 = 1 << 13;
    pub const MUTE_MEMBERS: u64 = 1 << 22;
    pub const DEAFEN_MEMBERS: u64 = 1 << 23;
    pub const MOVE_MEMBERS: u64 = 1 << 24;
    pub const MANAGE_ROLES: u64 = 1 << 28;
    pub const MODERATE_MEMBERS: u64 = 1 << 40;
}

pub(crate) fn role(value: &Value) -> Role {
    let flag = |key: &str| value[key].as_bool().unwrap_or(false);
    Role {
        id: id(&value["id"]),
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        color: value["color"].as_str().and_then(parse_color),
        position: value["position"].as_i64().unwrap_or(0) as i32,
        permissions: id(&value["permissions"]),
        hoist: flag("hoist"),
        managed: flag("managed"),
        mentionable: flag("mentionable"),
    }
}

pub(crate) fn id(value: &Value) -> u64 {
    match value {
        Value::String(text) => text.parse().unwrap_or(0),
        Value::Number(number) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

/// The ID of a message's author, found without reading the rest of what a
/// decorator was given: most plugins care for few authors. `None` where it
/// has to be read to be sure.
pub fn author_id(json: &str) -> Option<u64> {
    const AUTHOR: &str = r#""author":{"#;
    const ID: &str = r#""id":""#;
    // Neither can be in somebody's text, where a quote has a backslash.
    let author = &json[json.find(AUTHOR)? + AUTHOR.len()..];
    let (before, id) = author.split_once(ID)?;
    if before.contains('{') {
        return None;
    }
    id.split_once('"')?.0.parse().ok()
}

/// The ID of a message's author, for a plugin that needs no more of it.
pub fn author_of(json: &str) -> Option<u64> {
    author_id(json).or_else(|| headed(json).map(|line| line.message.author.id)).filter(|&author| author != 0)
}

/// The message a decorator was given.
pub fn headed(json: &str) -> Option<Headed> {
    let value: Value = serde_json::from_str(json).ok()?;
    let mut with_content = value.clone();
    if with_content.get("content").is_none_or(Value::is_null) {
        with_content["content"] = json!("");
    }
    Some(Headed {
        message: render::message(&with_content.to_string())?,
        name: value["name"].as_str().unwrap_or_default().to_owned(),
        time: value["time"].as_str().unwrap_or_default().to_owned(),
        pinned: value["pinned"].as_bool().unwrap_or(false),
        nonce: Some(id(&value["nonce"])).filter(|&nonce| nonce != 0),
        webhook: id(&value["webhook_id"]),
        utc_offset: value["utc_offset"].as_i64().unwrap_or(0) as i32,
        color: value["color"].as_str().and_then(parse_color),
        owner: value["owner"].as_bool().unwrap_or(false),
        roles: value["roles"].as_array().map(|roles| roles.iter().map(role).collect()),
        permissions: (!value["permissions"].is_null()).then(|| id(&value["permissions"])),
    })
}

/// What a decorator wants drawn differently. Empty, it changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decoration {
    /// Text to show in place of the author's name.
    pub name: Option<String>,
    /// A colour for the name, `0xRRGGBB`.
    pub color: Option<u32>,
    /// Short texts shown after the name.
    pub tags: Vec<String>,
    /// Text to show in place of the time.
    pub time: Option<String>,
    /// The member list only: the line under the name, or `""` for none.
    pub subtitle: Option<String>,
}

impl Decoration {
    pub fn subtitle(text: impl Into<String>) -> Self {
        Self { subtitle: Some(text.into()), ..Self::default() }
    }

    pub fn name(text: impl Into<String>) -> Self {
        Self { name: Some(text.into()), ..Self::default() }
    }

    pub fn color(rgb: u32) -> Self {
        Self { color: Some(rgb & 0xff_ffff), ..Self::default() }
    }

    pub fn tag(text: impl Into<String>) -> Self {
        Self { tags: vec![text.into()], ..Self::default() }
    }

    pub fn time(text: impl Into<String>) -> Self {
        Self { time: Some(text.into()), ..Self::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.color.is_none() && self.tags.is_empty() && self.time.is_none() && self.subtitle.is_none()
    }

    /// The decorator's answer, or `None` when it changes nothing.
    pub fn answer(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut answer = json!({});
        if let Some(name) = &self.name {
            answer["name"] = json!(name);
        }
        if let Some(color) = self.color {
            answer["color"] = json!(format!("#{color:06x}"));
        }
        if !self.tags.is_empty() {
            answer["tags"] = json!(self.tags);
        }
        if let Some(time) = &self.time {
            answer["time"] = json!(time);
        }
        if let Some(subtitle) = &self.subtitle {
            answer["subtitle"] = json!(subtitle);
        }
        Some(answer.to_string())
    }
}

/// `who=value` pairs from a setting, separated by commas, semicolons or
/// new lines; `who` is a user ID, a username or a display name.
pub fn assignments(text: &str) -> Vec<(String, String)> {
    text.split([',', ';', '\n'])
        .filter_map(|pair| pair.split_once('='))
        .map(|(who, value)| (who.trim().to_owned(), value.trim().to_owned()))
        .filter(|(who, value)| !who.is_empty() && !value.is_empty())
        .collect()
}

/// The value assigned to the author of `line`, by ID first, then by
/// username, then by the name shown, ignoring case.
pub fn assigned<'a>(pairs: &'a [(String, String)], line: &Headed) -> Option<&'a str> {
    let author = &line.message.author;
    let id = author.id.to_string();
    let named = |name: &str| pairs.iter().find(|(who, _)| !name.is_empty() && who.eq_ignore_ascii_case(name));
    pairs
        .iter()
        .find(|(who, _)| *who == id)
        .or_else(|| named(&author.username))
        .or_else(|| named(&line.name))
        .map(|(_, value)| value.as_str())
}

/// `#rrggbb` or `rrggbb` as `0xRRGGBB`.
pub fn parse_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

/// Days since 1970-01-01 as (year, month 1..=12, day 1..=31).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A moment, broken into its parts in some time zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moment {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    /// 0 for Sunday.
    pub weekday: u32,
}

impl Moment {
    /// `millis` since 1970 UTC, seen `offset` minutes from UTC.
    pub fn at(millis: u64, offset: i32) -> Self {
        let local = millis as i64 + i64::from(offset) * 60_000;
        let days = local.div_euclid(86_400_000);
        let rest = local.rem_euclid(86_400_000);
        let (year, month, day) = civil_from_days(days);
        Self {
            year,
            month,
            day,
            hour: (rest / 3_600_000) as u32,
            minute: (rest / 60_000 % 60) as u32,
            second: (rest / 1000 % 60) as u32,
            millisecond: (rest % 1000) as u32,
            weekday: (days + 4).rem_euclid(7) as u32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADED: &str = r##"{"id":"1300000000000000000","channel_id":"34","guild_id":null,"author":{"id":"56","username":"someone","global_name":"Some One","bot":false},"content":"hi","type":0,"flags":0,"timestamp":1730000000000,"attachments":0,"embeds":0,"name":"Some One","time":"Today at 12:00","pinned":true,"nonce":"1299999999999999999","webhook_id":null,"utc_offset":60,"color":"#ff8000"}"##;

    #[test]
    fn the_message_is_read() {
        let headed = headed(HEADED).unwrap();
        assert_eq!(headed.message.author.username, "someone");
        assert_eq!((headed.name.as_str(), headed.time.as_str()), ("Some One", "Today at 12:00"));
        assert!(headed.pinned);
        assert_eq!(headed.nonce, Some(1_299_999_999_999_999_999));
        assert_eq!((headed.webhook, headed.utc_offset, headed.color), (0, 60, Some(0xff8000)));
        assert!(!headed.owner);
        assert_eq!((headed.roles, headed.permissions), (None, None));
    }

    #[test]
    fn an_authors_id_is_found_without_reading_the_rest() {
        assert_eq!(author_id(HEADED), Some(56));
        let host = serde_json::json!({
            "content": "\"author\":{\"id\":\"9\"}", "id": "1",
            "author": {"username": "\"id\":\"8\"", "id": "7", "bot": false},
        });
        assert_eq!(author_id(&host.to_string()), Some(7));
        for unsure in ["", r#"{"author":{"username":"x"}}"#, r#"{"author":{"badge":{"id":"3"},"id":"7"}}"#, r#"{"author":{"id":"x"}}"#] {
            assert_eq!(author_id(unsure), None, "{unsure}");
        }
    }

    #[test]
    fn roles_are_read() {
        let json = HEADED.replace(
            r#""guild_id":null"#,
            r##""guild_id":"9","owner":true,"permissions":"8","roles":[{"id":"12","name":"Mods","color":"#00ff00","position":3,"permissions":"8192","hoist":true,"managed":false,"mentionable":true},{"id":"11","name":"Bots","color":null,"position":1,"permissions":"0","hoist":false,"managed":true,"mentionable":false}]"##,
        );
        let headed = headed(&json).unwrap();
        assert!(headed.owner);
        assert_eq!(headed.permissions, Some(permission::ADMINISTRATOR));
        let roles = headed.roles.unwrap();
        assert_eq!(roles.len(), 2);
        let mods = Role {
            id: 12,
            name: "Mods".into(),
            color: Some(0x00ff00),
            position: 3,
            permissions: permission::MANAGE_MESSAGES,
            hoist: true,
            managed: false,
            mentionable: true,
        };
        assert_eq!(roles[0], mods);
        assert_eq!((roles[1].color, roles[1].managed), (None, true));
    }

    #[test]
    fn users_are_matched_by_id_then_name() {
        let pairs = assignments("56 = #ff0000; Some One=b\nnobody=c,, bad");
        assert_eq!(pairs.len(), 3);
        let line = headed(HEADED).unwrap();
        assert_eq!(assigned(&pairs, &line), Some("#ff0000"));
        assert_eq!(assigned(&pairs[1..], &line), Some("b"));
        assert_eq!(assigned(&pairs[2..], &line), None);
    }

    #[test]
    fn an_answer_holds_only_what_changes() {
        assert_eq!(Decoration::default().answer(), None);
        assert_eq!(Decoration::color(0x12ab34).answer().as_deref(), Some(r##"{"color":"#12ab34"}"##));
        let both = Decoration { name: Some("a".into()), tags: vec!["b".into()], ..Decoration::default() };
        assert_eq!(both.answer().as_deref(), Some(r#"{"name":"a","tags":["b"]}"#));
        assert_eq!(Decoration::subtitle("").answer().as_deref(), Some(r#"{"subtitle":""}"#));
    }

    #[test]
    fn colours_and_moments_are_read() {
        assert_eq!(parse_color("#FF8000"), Some(0xff8000));
        assert_eq!(parse_color("ff8000"), Some(0xff8000));
        assert_eq!(parse_color("#ff80"), None);
        // 2024-10-27 03:33:20 UTC, a Sunday.
        let moment = Moment::at(1_730_000_000_000, 0);
        assert_eq!((moment.year, moment.month, moment.day), (2024, 10, 27));
        assert_eq!((moment.hour, moment.minute, moment.second, moment.weekday), (3, 33, 20, 0));
        let east = Moment::at(1_730_000_000_000, 330);
        assert_eq!((east.hour, east.minute), (9, 3));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }
}
