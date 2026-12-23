//! Telling the user of messages: which of them are for them, whose they
//! are and where, and what they say on one line.

use crate::{Named, SUPPRESS_NOTIFICATIONS, one_line, snowflake, user_name};
use protoncord_phoenix_api::{Event, Events, NAMED_CHANNEL, NAMED_GUILD, NAMED_USER};
use serde_json::Value;

/// Discord's message types a person writes: a message, a reply, and what a
/// slash command or one of a menu answers. The others are notices, such as
/// a pin or somebody joining.
const WRITTEN: [u64; 4] = [0, 19, 20, 23];
/// The relationships the events interface gives a user.
const FRIEND: i64 = 1;
const BLOCKED: i64 = 2;

/// Whether somebody wrote the message.
pub fn written(message: &Value) -> bool {
    WRITTEN.contains(&message["type"].as_u64().unwrap_or(0))
}

/// Which messages the user wants to be told of.
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    /// Those that mention them.
    pub mentions: bool,
    /// Those in DMs and group DMs.
    pub dms: bool,
    /// Those their friends write in servers.
    pub friends: bool,
}

impl Rules {
    /// The message of an event, if it is one to tell of: written by
    /// somebody not blocked, not sent silently, and met by a rule. The
    /// account's own are judged as anybody's, for the caller to leave out.
    /// Most messages end at the first test, before anything is parsed.
    pub fn message(self, events: Events, event: &Event<'_>) -> Option<Value> {
        let named = self.mentions && event.account != 0 && event.json.contains(&event.account.to_string());
        if !self.dm(event) && !named && !(self.friends && event.guild != 0) {
            return None;
        }
        self.judge(event, named, relationship(events, event.user))
    }

    fn dm(self, event: &Event<'_>) -> bool {
        self.dms && event.guild == 0
    }

    fn judge(self, event: &Event<'_>, named: bool, author: i64) -> Option<Value> {
        let friend = self.friends && event.guild != 0 && author == FRIEND;
        if author == BLOCKED || !(self.dm(event) || named || friend) {
            return None;
        }
        let message: Value = serde_json::from_str(event.json).ok()?;
        let silent = message["flags"].as_u64().unwrap_or(0) & SUPPRESS_NOTIFICATIONS != 0;
        if silent || !written(&message) {
            return None;
        }
        (self.dm(event) || friend || mentions(&message, event.account)).then_some(message)
    }
}

/// Whether the message mentions the user.
fn mentions(message: &Value, user: u64) -> bool {
    message["mentions"].as_array().into_iter().flatten().any(|each| snowflake(&each["id"]) == user)
}

/// Whether the account blocked a user.
pub fn blocked(events: Events, user: u64) -> bool {
    relationship(events, user) == BLOCKED
}

/// The account's relationship with a user, or 0 for none.
fn relationship(events: Events, user: u64) -> i64 {
    events.lookup(NAMED_USER, user).ok().and_then(|json| Named::parse(&json)).map_or(0, |user| user.kind)
}

/// Where a message was sent, as Discord's own notifications say it:
/// `#general, Tea Room`, a group DM's name, or nothing for a DM.
pub fn place(events: Events, event: &Event<'_>) -> String {
    let named = |kind, id| events.lookup(kind, id).ok().and_then(|json| Named::parse(&json));
    let guild = if event.guild == 0 { None } else { named(NAMED_GUILD, event.guild) };
    place_of(event.guild != 0, named(NAMED_CHANNEL, event.channel), guild)
}

fn place_of(server: bool, channel: Option<Named>, guild: Option<Named>) -> String {
    let group = channel.as_ref().is_some_and(|channel| channel.kind == 3);
    let name = |named: Option<Named>| named.map(|named| named.name).filter(|name| !name.is_empty());
    if !server {
        return if group { name(channel).unwrap_or_else(|| "group DM".to_owned()) } else { String::new() };
    }
    match (name(channel), name(guild)) {
        (Some(channel), Some(guild)) => format!("#{channel}, {guild}"),
        (Some(channel), None) => format!("#{channel}"),
        (None, guild) => guild.unwrap_or_else(|| "a server".to_owned()),
    }
}

/// Who wrote a message, and where in brackets: `Ann (#general, Tea Room)`.
pub fn title(message: &Value, place: &str) -> String {
    let name = user_name(&message["author"]).unwrap_or("Someone");
    if place.is_empty() { name.to_owned() } else { format!("{name} ({place})") }
}

/// What a message says, on one line of at most `longest` characters:
/// people and emoji by name, and in a few words what has no text.
pub fn said(message: &Value, longest: usize) -> String {
    let text = message["content"].as_str().unwrap_or_default();
    if !text.trim().is_empty() {
        return one_line(&named(text, &message["mentions"]), longest);
    }
    let has = |list: &str| message[list].as_array().is_some_and(|items| !items.is_empty());
    let embed = &message["embeds"][0];
    if has("message_snapshots") {
        "Forwarded a message".to_owned()
    } else if has("sticker_items") {
        "Sent a sticker".to_owned()
    } else if has("attachments") {
        "Sent a file".to_owned()
    } else if message["poll"].is_object() {
        "Sent a poll".to_owned()
    } else if let Some(text) = embed["title"].as_str().or(embed["description"].as_str()).filter(|text| !text.trim().is_empty()) {
        one_line(text, longest)
    } else {
        "Sent a message".to_owned()
    }
}

/// `text` with what Discord writes as IDs written as names.
fn named(text: &str, mentions: &Value) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        plain.push_str(&rest[..at]);
        rest = &rest[at..];
        let shown = rest.find('>').and_then(|end| Some((tag(&rest[1..end], mentions)?, end)));
        if let Some((shown, end)) = shown {
            plain.push_str(&shown);
            rest = &rest[end + 1..];
        } else {
            plain.push('<');
            rest = &rest[1..];
        }
    }
    plain.push_str(rest);
    plain
}

/// What `<inside>` is of: a user, role, channel or custom emoji.
fn tag(inside: &str, mentions: &Value) -> Option<String> {
    let id = |digits: &str| digits.parse::<u64>().ok();
    if let Some(role) = inside.strip_prefix("@&") {
        return id(role).map(|_| "@role".to_owned());
    }
    if let Some(user) = inside.strip_prefix('@') {
        let user = id(user.strip_prefix('!').unwrap_or(user))?;
        let user = mentions.as_array().into_iter().flatten().find(|each| snowflake(&each["id"]) == user);
        return Some(format!("@{}", user.and_then(user_name).unwrap_or("someone")));
    }
    if let Some(channel) = inside.strip_prefix('#') {
        return id(channel).map(|_| "#channel".to_owned());
    }
    let (name, emoji) = inside.strip_prefix("a:").or_else(|| inside.strip_prefix(':'))?.split_once(':')?;
    id(emoji).map(|_| format!(":{name}:"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ALL: Rules = Rules { mentions: true, dms: true, friends: true };
    const FIRST: Rules = Rules { mentions: true, dms: true, friends: false };

    fn judged(rules: Rules, guild: u64, message: &Value, author: i64) -> bool {
        let json = message.to_string();
        let event = Event { kind: 0, account: 7, channel: 1, guild, user: 2, message: 3, text: "", previous: None, json: &json };
        rules.judge(&event, rules.mentions && json.contains("\"7\""), author).is_some()
    }

    #[test]
    fn mentions_dms_and_friends_are_told_of() {
        let mention = json!({"mentions": [{"id": "7", "username": "me"}]});
        let plain = json!({"mentions": []});
        assert!(judged(FIRST, 5, &mention, 0));
        assert!(judged(FIRST, 0, &plain, 0));
        assert!(!judged(FIRST, 5, &plain, FRIEND));
        assert!(judged(ALL, 5, &plain, FRIEND));
        assert!(!judged(ALL, 5, &plain, 0));
        assert!(!judged(Rules { mentions: false, ..FIRST }, 5, &mention, 0));
        assert!(!judged(Rules { dms: false, ..FIRST }, 0, &plain, 0));
        // The ID somewhere else in the message is not a mention.
        assert!(!judged(FIRST, 5, &json!({"mentions": [], "content": "7", "nonce": "7"}), 0));
    }

    #[test]
    fn blocked_people_notices_and_silent_messages_are_not_told_of() {
        let plain = json!({"mentions": []});
        assert!(!judged(ALL, 0, &plain, BLOCKED));
        assert!(!judged(ALL, 0, &json!({"type": 6}), 0));
        assert!(judged(ALL, 0, &json!({"type": 19}), 0));
        assert!(!judged(ALL, 0, &json!({"flags": SUPPRESS_NOTIFICATIONS}), 0));
        assert!(!judged(ALL, 0, &json!("not a message"), BLOCKED));
    }

    #[test]
    fn a_message_is_titled_with_its_place() {
        let named = |name: &str, kind: i64| Some(Named { id: 1, name: name.into(), kind, ..Named::default() });
        assert_eq!(place_of(true, named("general", 0), named("Tea Room", 0)), "#general, Tea Room");
        assert_eq!(place_of(true, None, named("Tea Room", 0)), "Tea Room");
        assert_eq!(place_of(true, named("general", 0), None), "#general");
        assert_eq!(place_of(true, None, None), "a server");
        assert_eq!(place_of(false, named("Club", 3), None), "Club");
        assert_eq!(place_of(false, named("", 3), None), "group DM");
        assert_eq!(place_of(false, named("Ann", 1), None), "");
        let message = json!({"author": {"username": "ann", "global_name": "Ann"}});
        assert_eq!(title(&message, "#general, Tea Room"), "Ann (#general, Tea Room)");
        assert_eq!(title(&message, ""), "Ann");
        assert_eq!(title(&Value::Null, ""), "Someone");
    }

    #[test]
    fn text_is_said_with_names_on_one_line() {
        let message = json!({
            "content": "hi <@7> and <@!8>,\n<@9> <@&1> <#2> <a:wave:3> <:ok:4> 1 < 2 <b>",
            "mentions": [{"id": "7", "username": "me", "global_name": "Me"}, {"id": "8", "username": "bo"}],
        });
        assert_eq!(said(&message, 200), "hi @Me and @bo, @someone @role #channel :wave: :ok: 1 < 2 <b>");
        assert_eq!(said(&json!({"content": "x".repeat(300)}), 200).chars().count(), 201);
        assert_eq!(said(&json!({"content": "<"}), 200), "<");
    }

    #[test]
    fn a_message_without_text_says_what_it_is() {
        assert_eq!(said(&json!({"content": " ", "attachments": [{}]}), 200), "Sent a file");
        assert_eq!(said(&json!({"sticker_items": [{}]}), 200), "Sent a sticker");
        assert_eq!(said(&json!({"message_snapshots": [{}]}), 200), "Forwarded a message");
        assert_eq!(said(&json!({"poll": {}}), 200), "Sent a poll");
        assert_eq!(said(&json!({"embeds": [{"title": "Build passed"}]}), 200), "Build passed");
        assert_eq!(said(&json!({"embeds": "?", "attachments": null}), 200), "Sent a message");
        assert_eq!(said(&Value::Null, 200), "Sent a message");
    }
}
