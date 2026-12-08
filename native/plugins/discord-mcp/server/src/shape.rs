//! Discord's objects as tools return them: what a reader needs, under
//! plain names, with everything empty left out.

use crate::{
    json::{colour, each, items, nonzero, text, tidy},
    time::snowflake_time,
};
use serde_json::{Value, json};

fn channel_type(kind: &Value) -> Value {
    let name = match kind.as_u64() {
        Some(0) => "text",
        Some(1) => "dm",
        Some(2) => "voice",
        Some(3) => "group_dm",
        Some(4) => "category",
        Some(5) => "announcement",
        Some(10) => "announcement_thread",
        Some(11) => "public_thread",
        Some(12) => "private_thread",
        Some(13) => "stage",
        Some(14) => "directory",
        Some(15) => "forum",
        Some(16) => "media",
        _ => return json!(format!("type_{kind}")),
    };
    json!(name)
}

fn relationship_type(kind: &Value) -> Value {
    let name = match kind.as_u64() {
        Some(1) => "friend",
        Some(2) => "blocked",
        Some(3) => "incoming_request",
        Some(4) => "outgoing_request",
        Some(5) => "implicit",
        Some(6) => "suggestion",
        _ => return json!(format!("type_{kind}")),
    };
    json!(name)
}

fn message_type(kind: &Value) -> Value {
    let name = match kind.as_u64() {
        Some(0) => "message",
        Some(1) => "recipient_added",
        Some(2) => "recipient_removed",
        Some(3) => "call",
        Some(4) => "group_renamed",
        Some(5) => "group_icon_changed",
        Some(6) => "pin_notice",
        Some(7) => "member_joined",
        Some(8) => "boost",
        Some(9) => "boost_tier_1",
        Some(10) => "boost_tier_2",
        Some(11) => "boost_tier_3",
        Some(12) => "channel_follow",
        Some(18) => "thread_created",
        Some(19) => "reply",
        Some(20) => "command",
        Some(21) => "thread_starter",
        Some(22) => "invite_reminder",
        Some(23) => "context_menu_command",
        Some(24) => "automod",
        Some(46) => "poll_result",
        _ => return json!(format!("type_{kind}")),
    };
    json!(name)
}

/// The name a user shows: the one they chose, or their username.
fn shown_name(user: &Value) -> Value {
    json!(text(&user["global_name"]).or_else(|| text(&user["username"])))
}

pub fn user(user: &Value) -> Value {
    if !user.is_object() {
        return Value::Null;
    }
    tidy(json!({
        "id": user["id"],
        "name": shown_name(user),
        "username": user["username"],
        "bot": user["bot"] == true,
        "system": user["system"] == true,
    }))
}

/// An emoji as it is written: the character, or `name:id` of a custom one.
fn emoji_name(emoji: &Value) -> Value {
    match (text(&emoji["id"]), text(&emoji["name"])) {
        (Some(id), name) => json!(format!("{}:{id}", name.unwrap_or_default())),
        (None, name) => json!(name),
    }
}

pub fn attachment(file: &Value) -> Value {
    tidy(json!({
        "id": file["id"],
        "filename": file["filename"],
        "size": file["size"],
        "content_type": file["content_type"],
        "url": file["url"],
        "description": file["description"],
        "width": file["width"],
        "height": file["height"],
        "voice_message_seconds": if text(&file["waveform"]).is_some() { file["duration_secs"].clone() } else { Value::Null },
        "spoiler": file["filename"].as_str().is_some_and(|name| name.starts_with("SPOILER_")),
    }))
}

fn embed(embed: &Value) -> Value {
    let image = if embed["image"]["url"].is_null() { &embed["thumbnail"]["url"] } else { &embed["image"]["url"] };
    tidy(json!({
        "type": embed["type"],
        "title": embed["title"],
        "description": embed["description"],
        "url": embed["url"],
        "author": embed["author"]["name"],
        "footer": embed["footer"]["text"],
        "image": image,
        "video": embed["video"]["url"],
        "fields": each(&embed["fields"], |field| json!({ "name": field["name"], "value": field["value"] })),
    }))
}

fn poll(poll: &Value) -> Value {
    if !poll.is_object() {
        return Value::Null;
    }
    let counts = items(&poll["results"]["answer_counts"]);
    let answers = items(&poll["answers"]).iter().map(|answer| {
        let count = counts.iter().find(|count| count["id"] == answer["answer_id"]);
        tidy(json!({
            "id": answer["answer_id"],
            "text": answer["poll_media"]["text"],
            "emoji": emoji_name(&answer["poll_media"]["emoji"]),
            "votes": count.and_then(|count| count["count"].as_u64()).unwrap_or(0),
            "voted": count.is_some_and(|count| count["me_voted"] == true),
        }))
    });
    tidy(json!({
        "question": poll["question"]["text"],
        "answers": answers.collect::<Vec<_>>(),
        "multiple_choice": poll["allow_multiselect"] == true,
        "ends": poll["expiry"],
        "ended": poll["results"]["is_finalized"] == true,
    }))
}

/// What a message's buttons and menus are labelled.
fn buttons(components: &Value) -> Value {
    let labels: Vec<&Value> = items(components)
        .iter()
        .flat_map(|row| match row["components"].as_array() {
            Some(parts) => parts.iter().collect::<Vec<_>>(),
            None => vec![row],
        })
        .filter_map(|part| ["label", "placeholder", "custom_id"].iter().map(|name| &part[*name]).find(|label| text(label).is_some()))
        .collect();
    json!(labels)
}

pub fn message(message: &Value) -> Value {
    if !message.is_object() {
        return Value::Null;
    }
    let reference = &message["message_reference"];
    let replied = &message["referenced_message"];
    let reply_to = if reference.is_object() && reference["type"] != 1 {
        tidy(json!({
            "message_id": reference["message_id"],
            "channel_id": if reference["channel_id"] == message["channel_id"] { &Value::Null } else { &reference["channel_id"] },
            "author": user(&replied["author"]),
            "content": replied["content"].as_str().map(|content| content.chars().take(300).collect::<String>()),
        }))
    } else {
        Value::Null
    };
    let forwarded = each(&message["message_snapshots"], |snapshot| {
        tidy(json!({
            "from_channel_id": reference["channel_id"],
            "from_message_id": reference["message_id"],
            "content": snapshot["message"]["content"],
            "attachments": each(&snapshot["message"]["attachments"], attachment),
            "embeds": each(&snapshot["message"]["embeds"], embed),
        }))
    });
    let interaction = &message["interaction"];
    let metadata = &message["interaction_metadata"];
    let command = if interaction.is_object() || metadata.is_object() {
        let by = if interaction["user"].is_object() { &interaction["user"] } else { &metadata["user"] };
        tidy(json!({ "name": interaction["name"], "user": user(by) }))
    } else {
        Value::Null
    };
    tidy(json!({
        "id": message["id"],
        "channel_id": message["channel_id"],
        "server_id": message["guild_id"],
        "type": message_type(&message["type"]),
        "author": user(&message["author"]),
        "webhook": !message["webhook_id"].is_null() && !metadata.is_object(),
        "content": message["content"],
        "sent": message["timestamp"],
        "edited": message["edited_timestamp"],
        "pinned": message["pinned"] == true,
        "silent": message["flags"].as_u64().unwrap_or(0) & 4096 != 0,
        "reply_to": reply_to,
        "forwarded": forwarded,
        "attachments": each(&message["attachments"], attachment),
        "embeds": each(&message["embeds"], embed),
        "stickers": each(&message["sticker_items"], |sticker| json!({ "id": sticker["id"], "name": sticker["name"] })),
        "reactions": each(&message["reactions"], |reaction| {
            tidy(json!({ "emoji": emoji_name(&reaction["emoji"]), "count": reaction["count"], "mine": reaction["me"] == true }))
        }),
        "mentions": each(&message["mentions"], user),
        "mentions_everyone": message["mention_everyone"] == true,
        "mentioned_roles": message["mention_roles"],
        "poll": poll(&message["poll"]),
        "thread": if message["thread"].is_object() { json!({ "id": message["thread"]["id"], "name": message["thread"]["name"] }) } else { Value::Null },
        "command": command,
        "buttons": buttons(&message["components"]),
    }))
}

pub fn channel(channel: &Value) -> Value {
    if !channel.is_object() {
        return Value::Null;
    }
    let recipients = items(&channel["recipients"]);
    // A DM has no name of its own: it is named for who is in it.
    let name = match (&channel["name"], recipients.is_empty()) {
        (Value::Null, false) => {
            json!(recipients.iter().filter_map(|user| shown_name(user).as_str().map(str::to_owned)).collect::<Vec<_>>().join(", "))
        }
        (name, _) => name.clone(),
    };
    let last = text(&channel["last_message_id"]);
    tidy(json!({
        "id": channel["id"],
        "type": channel_type(&channel["type"]),
        "name": name,
        "server_id": channel["guild_id"],
        "category_id": if channel["type"] == 4 { &Value::Null } else { &channel["parent_id"] },
        "position": channel["position"],
        "topic": channel["topic"],
        "nsfw": channel["nsfw"] == true,
        "slowmode_seconds": nonzero(&channel["rate_limit_per_user"]),
        "recipients": each(&channel["recipients"], user),
        "owner_id": channel["owner_id"],
        "last_message_id": channel["last_message_id"],
        "last_activity": last.and_then(snowflake_time),
        "archived": channel["thread_metadata"]["archived"] == true,
        "locked": channel["thread_metadata"]["locked"] == true,
        "message_count": channel["message_count"],
        "member_count": channel["member_count"],
        "user_limit": nonzero(&channel["user_limit"]),
        "tags": each(&channel["available_tags"], |tag| json!({ "id": tag["id"], "name": tag["name"] })),
        "applied_tags": channel["applied_tags"],
    }))
}

pub fn server(server: &Value) -> Value {
    let count = |list: &Value| list.as_array().map(Vec::len);
    tidy(json!({
        "id": server["id"],
        "name": server["name"],
        "description": server["description"],
        "owner": server["owner"] == true,
        "owner_id": server["owner_id"],
        "members": server["approximate_member_count"],
        "online": server["approximate_presence_count"],
        "created": server["id"].as_str().and_then(snowflake_time),
        "boost_tier": nonzero(&server["premium_tier"]),
        "boosts": nonzero(&server["premium_subscription_count"]),
        "vanity_invite": server["vanity_url_code"],
        "verification_level": server["verification_level"],
        "features": server["features"],
        "roles": count(&server["roles"]),
        "emojis": count(&server["emojis"]),
        "stickers": count(&server["stickers"]),
        "rules_channel_id": server["rules_channel_id"],
        "system_channel_id": server["system_channel_id"],
    }))
}

pub fn role(role: &Value) -> Value {
    tidy(json!({
        "id": role["id"],
        "name": role["name"],
        "color": role["color"].as_u64().filter(|number| *number != 0).map(colour),
        "position": role["position"],
        "shown_separately": role["hoist"] == true,
        "mentionable": role["mentionable"] == true,
        "managed": role["managed"] == true,
        "permissions": role["permissions"],
    }))
}

pub fn member(member: &Value) -> Value {
    let about = tidy(json!({
        "nickname": member["nick"],
        "roles": member["roles"],
        "joined": member["joined_at"],
        "timed_out_until": member["communication_disabled_until"],
        "boosting_since": member["premium_since"],
        "pending": member["pending"] == true,
    }));
    crate::json::merged(user(&member["user"]), about)
}

pub fn relationship(relationship: &Value) -> Value {
    let about = tidy(json!({
        "relationship": relationship_type(&relationship["type"]),
        "nickname": relationship["nickname"],
        "since": relationship["since"],
    }));
    crate::json::merged(user(&relationship["user"]), about)
}

pub fn invite(invite: &Value) -> Value {
    let named = |thing: &Value| if thing.is_object() { json!({ "id": thing["id"], "name": thing["name"] }) } else { Value::Null };
    tidy(json!({
        "code": invite["code"],
        "server": named(&invite["guild"]),
        "channel": named(&invite["channel"]),
        "inviter": user(&invite["inviter"]),
        "members": invite["approximate_member_count"],
        "online": invite["approximate_presence_count"],
        "uses": invite["uses"],
        "max_uses": nonzero(&invite["max_uses"]),
        "expires": invite["expires_at"],
        "temporary": invite["temporary"] == true,
        "created": invite["created_at"],
    }))
}

/// One thing that happened, as the plugin reports it to a subscription.
pub fn event(event: &Value) -> Value {
    let kind = event["event"].as_str().unwrap_or_default();
    let written = matches!(kind, "message_create" | "message_update");
    tidy(json!({
        "event": event["event"],
        "channel_id": event["channel"],
        "server_id": event["server"],
        "user_id": event["user"],
        "message_id": event["message"],
        "message": if written { message(&event["data"]) } else { Value::Null },
        "text": if written { &Value::Null } else { &event["text"] },
        "previous": event["previous"],
        "data": if written || kind == "message_delete" { &Value::Null } else { &event["data"] },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_shaped_for_reading() {
        let shaped = message(&json!({
            "id": "1000000000000000000", "channel_id": "5", "type": 19, "content": "hello", "timestamp": "2025-01-02T03:04:05+00:00",
            "edited_timestamp": null, "pinned": false, "flags": 4096,
            "author": {"id": "7", "username": "ann", "global_name": "Ann"}, "mention_everyone": false, "mentions": [], "mention_roles": [],
            "attachments": [{"id": "9", "filename": "SPOILER_a.png", "size": 10, "url": "https://cdn.discordapp.com/a.png", "content_type": "image/png"}],
            "reactions": [{"emoji": {"id": null, "name": "\u{1F44D}"}, "count": 2, "me": true}, {"emoji": {"id": "33", "name": "party"}, "count": 1, "me": false}],
            "message_reference": {"message_id": "8", "channel_id": "5"},
            "referenced_message": {"author": {"id": "6", "username": "bo"}, "content": "x".repeat(400)},
            "poll": {"question": {"text": "Tea?"}, "answers": [{"answer_id": 1, "poll_media": {"text": "Yes"}}, {"answer_id": 2, "poll_media": {"text": "No"}}],
                "allow_multiselect": false, "results": {"answer_counts": [{"id": 1, "count": 3, "me_voted": true}]}},
            "components": [{"type": 1, "components": [{"type": 2, "label": "Join"}, {"type": 3, "placeholder": "Pick one", "custom_id": "pick"}]}],
        }));
        assert_eq!(shaped["author"], json!({"id": "7", "name": "Ann", "username": "ann"}));
        assert_eq!(shaped["type"], "reply");
        assert_eq!(shaped["silent"], true);
        assert!(shaped.get("pinned").is_none() && shaped.get("edited").is_none() && shaped.get("mentions").is_none());
        assert_eq!(shaped["reactions"], json!([{"emoji": "\u{1F44D}", "count": 2, "mine": true}, {"emoji": "party:33", "count": 1}]));
        assert_eq!(shaped["reply_to"]["message_id"], "8");
        assert!(shaped["reply_to"].get("channel_id").is_none());
        assert_eq!(shaped["reply_to"]["author"]["name"], "bo");
        assert_eq!(shaped["reply_to"]["content"].as_str().unwrap().len(), 300);
        assert_eq!(shaped["attachments"][0]["spoiler"], true);
        assert_eq!(shaped["poll"]["answers"], json!([{"id": 1, "text": "Yes", "votes": 3, "voted": true}, {"id": 2, "text": "No", "votes": 0}]));
        assert_eq!(shaped["buttons"], json!(["Join", "Pick one"]));

        let forwarded = message(&json!({
            "id": "2", "channel_id": "5", "type": 0, "content": "",
            "message_reference": {"type": 1, "channel_id": "4", "message_id": "3"}, "message_snapshots": [{"message": {"content": "passed on"}}],
        }));
        assert!(forwarded.get("reply_to").is_none());
        assert_eq!(forwarded["forwarded"], json!([{"from_channel_id": "4", "from_message_id": "3", "content": "passed on"}]));
        assert_eq!(message(&json!({"id": "3", "type": 99}))["type"], "type_99");
        assert_eq!(message(&Value::Null), Value::Null);
    }

    #[test]
    fn channels_servers_and_people_are_shaped() {
        let dm = channel(&json!({"id": "5", "type": 1, "last_message_id": "175928847299117063",
            "recipients": [{"id": "7", "username": "ann", "global_name": "Ann"}, {"id": "8", "username": "bo", "global_name": null}]}));
        assert_eq!(dm["type"], "dm");
        assert_eq!(dm["name"], "Ann, bo");
        assert_eq!(dm["last_activity"], "2016-04-30T11:18:25.796Z");
        let text = channel(&json!({"id": "6", "type": 0, "name": "general", "guild_id": "40", "parent_id": "41", "rate_limit_per_user": 0, "nsfw": false}));
        assert_eq!(text, json!({"id": "6", "type": "text", "name": "general", "server_id": "40", "category_id": "41"}));
        assert!(channel(&json!({"id": "41", "type": 4, "name": "Talk", "parent_id": null})).get("category_id").is_none());

        let shaped = role(&json!({"id": "9", "name": "Mods", "color": 0x00ff00, "position": 3, "hoist": true, "permissions": "8"}));
        assert_eq!(shaped, json!({"id": "9", "name": "Mods", "color": "#00ff00", "position": 3, "shown_separately": true, "permissions": "8"}));
        assert!(role(&json!({"id": "9", "name": "Plain", "color": 0})).get("color").is_none());

        let joined = member(&json!({"user": {"id": "7", "username": "ann"}, "nick": "A", "roles": ["9"], "joined_at": "2020-01-01T00:00:00Z"}));
        assert_eq!(joined, json!({"id": "7", "name": "ann", "username": "ann", "nickname": "A", "roles": ["9"], "joined": "2020-01-01T00:00:00Z"}));
        assert_eq!(relationship(&json!({"type": 3, "user": {"id": "7", "username": "ann"}}))["relationship"], "incoming_request");
        assert_eq!(server(&json!({"id": "175928847299117063", "name": "S", "roles": [1, 2], "premium_tier": 0}))["roles"], 2);
        assert_eq!(invite(&json!({"code": "abc", "guild": {"id": "40", "name": "S", "icon": "x"}, "max_uses": 0}))["server"], json!({"id": "40", "name": "S"}));
    }

    #[test]
    fn an_event_carries_what_its_kind_needs() {
        let said = event(&json!({"event": "message_create", "channel": "5", "user": "7", "message": "9", "text": "hi",
            "data": {"id": "9", "channel_id": "5", "type": 0, "content": "hi", "author": {"id": "7", "username": "ann"}}}));
        assert_eq!(said["message"]["content"], "hi");
        assert!(said.get("text").is_none() && said.get("data").is_none());
        let gone = event(&json!({"event": "message_delete", "channel": "5", "message": "8", "previous": "gone", "data": {"id": "8"}}));
        assert_eq!(gone, json!({"event": "message_delete", "channel_id": "5", "message_id": "8", "previous": "gone"}));
        assert_eq!(event(&json!({"event": "typing_start", "channel": "5", "user": "7", "data": {"user_id": "7"}}))["data"], json!({"user_id": "7"}));
    }
}
