//! Moderating and managing servers. Every tool here needs Moderate and
//! manage servers switched on, and the account's permission in the server.

use super::{Tools, done, given, invite_code, number, on, s, texts};
use crate::{
    json::{self, items, tidy},
    schema::{channel, choice, choice_or, count, count_or, flag, id, list, message, role, server, short, text, user},
    shape, time,
};
use serde_json::{Map, Value, json};
use std::{fs, path::Path};

const MODERATES: &str = "Needs Moderate and manage servers, and the account's permission in that server.";

/// The largest image an emoji is made from.
const MAX_EMOJI: usize = 256 * 1024;

/// What kind of image a file is, by its name: as a data link says it.
fn image_kind(path: &str) -> Option<&'static str> {
    match Path::new(path).extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpeg"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        _ => None,
    }
}

fn webhook(hook: &Value) -> Value {
    let url = match (hook["id"].as_str(), json::text(&hook["token"])) {
        (Some(id), Some(token)) => json!(format!("https://discord.com/api/webhooks/{id}/{token}")),
        _ => Value::Null,
    };
    tidy(json!({ "id": hook["id"], "name": hook["name"], "channel_id": hook["channel_id"], "url": url, "made_by": shape::user(&hook["user"]) }))
}

pub(super) fn add(tools: &mut Tools) {
    let moderated = |what: &str| format!("{what} {MODERATES}");

    tools.add(
        "discord_kick_member",
        &moderated("Kick a member from a server."),
        json!({ "server_id": server(), "user_id": user() }),
        &["server_id", "user_id"],
        |context, args| {
            context.discord("DELETE", &format!("/guilds/{}/members/{}", s(args, "server_id"), s(args, "user_id")), &[], None)?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_ban_member",
        &moderated("Ban a user from a server, optionally deleting their recent messages."),
        json!({ "server_id": server(), "user_id": user(), "delete_message_hours": count_or("Delete what they wrote in this many hours", 0, 168, 0) }),
        &["server_id", "user_id"],
        |context, args| {
            let body = json!({ "delete_message_seconds": number(args, "delete_message_hours").unwrap_or(0) * 3600 });
            context.discord("PUT", &format!("/guilds/{}/bans/{}", s(args, "server_id"), s(args, "user_id")), &[], Some(body))?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_unban_member",
        &moderated("Lift a ban."),
        json!({ "server_id": server(), "user_id": user() }),
        &["server_id", "user_id"],
        |context, args| {
            context.discord("DELETE", &format!("/guilds/{}/bans/{}", s(args, "server_id"), s(args, "user_id")), &[], None)?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_timeout_member",
        &moderated("Time a member out, or with 0 minutes end their timeout."),
        json!({ "server_id": server(), "user_id": user(), "minutes": count("How long, at most 28 days", 0, 40320) }),
        &["server_id", "user_id", "minutes"],
        |context, args| {
            let until = number(args, "minutes").filter(|minutes| *minutes > 0).map(|minutes| time::iso(time::now() + minutes * 60_000));
            let member = format!("/guilds/{}/members/{}", s(args, "server_id"), s(args, "user_id"));
            context.discord("PATCH", &member, &[], Some(json!({ "communication_disabled_until": until })))?;
            Ok(done(json!({ "timed_out_until": until })))
        },
    );

    tools.add(
        "discord_edit_member",
        &moderated("Change a member: nickname, roles, server mute or deafen, or move them to another voice channel."),
        json!({
            "server_id": server(),
            "user_id": user(),
            "nickname": short("A new nickname; empty clears it", 32),
            "add_role_ids": list(role(), "Roles to give", 50),
            "remove_role_ids": list(role(), "Roles to take", 50),
            "voice_muted": flag("Server-mute them in voice"),
            "voice_deafened": flag("Server-deafen them in voice"),
            "move_to_voice_channel_id": id("Move them to this voice channel"),
            "disconnect_from_voice": flag("Disconnect them from voice"),
        }),
        &["server_id", "user_id"],
        |context, args| {
            let member = format!("/guilds/{}/members/{}", s(args, "server_id"), s(args, "user_id"));
            for role in texts(args, "add_role_ids") {
                context.discord("PUT", &format!("{member}/roles/{role}"), &[], None)?;
            }
            for role in texts(args, "remove_role_ids") {
                context.discord("DELETE", &format!("{member}/roles/{role}"), &[], None)?;
            }
            let mut body = Map::new();
            if !args["nickname"].is_null() {
                body.insert("nick".to_owned(), json!(given(args, "nickname")));
            }
            if !args["voice_muted"].is_null() {
                body.insert("mute".to_owned(), args["voice_muted"].clone());
            }
            if !args["voice_deafened"].is_null() {
                body.insert("deaf".to_owned(), args["voice_deafened"].clone());
            }
            if let Some(channel) = given(args, "move_to_voice_channel_id") {
                body.insert("channel_id".to_owned(), json!(channel));
            }
            if on(args, "disconnect_from_voice") {
                body.insert("channel_id".to_owned(), Value::Null);
            }
            if !body.is_empty() {
                context.discord("PATCH", &member, &[], Some(Value::Object(body)))?;
            }
            Ok(shape::member(&context.get(&member, &[])?))
        },
    );

    tools.add(
        "discord_edit_role",
        &moderated("Create a role (no role_id), change one, or with delete remove it."),
        json!({
            "server_id": server(),
            "role_id": role(),
            "name": short("Its name", 100),
            "color": text("A colour as #rrggbb"),
            "shown_separately": flag("List its members apart"),
            "mentionable": flag("Let anyone mention it"),
            "permissions": text("Its permissions as Discord's number"),
            "delete": flag("Delete the role"),
        }),
        &["server_id"],
        |context, args| {
            let roles = format!("/guilds/{}/roles", s(args, "server_id"));
            let role = given(args, "role_id");
            if on(args, "delete") {
                let role = role.ok_or("Give role_id to delete.")?;
                context.discord("DELETE", &format!("{roles}/{role}"), &[], None)?;
                return Ok(done(json!({ "deleted": role })));
            }
            let mut body = tidy(json!({ "name": args["name"], "permissions": args["permissions"] }));
            if let Some(colour) = given(args, "color") {
                body["color"] = json!(json::colour_number(colour).ok_or("color must be a colour as #rrggbb.")?);
            }
            if !args["shown_separately"].is_null() {
                body["hoist"] = args["shown_separately"].clone();
            }
            if !args["mentionable"].is_null() {
                body["mentionable"] = args["mentionable"].clone();
            }
            let changed = match role {
                Some(role) => context.discord("PATCH", &format!("{roles}/{role}"), &[], Some(body))?,
                None => context.discord("POST", &roles, &[], Some(body))?,
            };
            Ok(shape::role(&changed))
        },
    );

    tools.add(
        "discord_create_channel",
        &moderated("Create a channel or a category in a server."),
        json!({
            "server_id": server(),
            "name": short("Its name", 100),
            "type": choice_or(&["text", "voice", "category", "announcement", "stage", "forum"], "text"),
            "category_id": id("The category to put it in"),
            "topic": short("Its topic", 1024),
            "nsfw": flag("Age-restricted"),
        }),
        &["server_id", "name"],
        |context, args| {
            let kind = match given(args, "type").unwrap_or("text") {
                "voice" => 2,
                "category" => 4,
                "announcement" => 5,
                "stage" => 13,
                "forum" => 15,
                _ => 0,
            };
            // `tidy` would drop the 0 of a text channel's type with what is empty.
            let mut body = tidy(json!({ "name": args["name"], "parent_id": args["category_id"], "topic": args["topic"], "nsfw": args["nsfw"] }));
            body["type"] = json!(kind);
            Ok(shape::channel(&context.discord("POST", &format!("/guilds/{}/channels", s(args, "server_id")), &[], Some(body))?))
        },
    );

    tools.add(
        "discord_edit_channel",
        &moderated("Change a server channel or a thread: name, topic, slowmode, category, position, or archive and lock a thread."),
        json!({
            "channel_id": channel(),
            "name": short("A new name", 100),
            "topic": short("A new topic; empty clears it", 1024),
            "nsfw": flag("Age-restricted"),
            "slowmode_seconds": count("Seconds between a member's messages", 0, 21600),
            "category_id": id("Move it to this category"),
            "position": count("Its place among its siblings", 0, 500),
            "archived": flag("Archive or unarchive a thread"),
            "locked": flag("Lock or unlock a thread"),
        }),
        &["channel_id"],
        |context, args| {
            let named = [
                ("name", "name"),
                ("topic", "topic"),
                ("nsfw", "nsfw"),
                ("slowmode_seconds", "rate_limit_per_user"),
                ("category_id", "parent_id"),
                ("position", "position"),
                ("archived", "archived"),
                ("locked", "locked"),
            ];
            let body: Map<String, Value> =
                named.iter().filter(|(from, _)| !args[*from].is_null()).map(|(from, to)| ((*to).to_owned(), args[*from].clone())).collect();
            if body.is_empty() {
                return Err("Give something to change.".to_owned());
            }
            Ok(shape::channel(&context.discord("PATCH", &format!("/channels/{}", s(args, "channel_id")), &[], Some(Value::Object(body)))?))
        },
    );

    tools.add(
        "discord_delete_channel",
        &moderated("Delete a server channel or a thread, with everything in it. It cannot be undone."),
        json!({ "channel_id": channel() }),
        &["channel_id"],
        |context, args| {
            context.discord("DELETE", &format!("/channels/{}", s(args, "channel_id")), &[], None)?;
            Ok(done(json!({ "deleted": args["channel_id"] })))
        },
    );

    tools.add(
        "discord_set_channel_permission",
        &moderated("Set, or with remove clear, what a role or a member may do in one channel."),
        json!({
            "channel_id": channel(),
            "target_id": id("The role's or the member's ID"),
            "target": choice(&["role", "member"]),
            "allow": text("Permissions to allow, as Discord's number"),
            "deny": text("Permissions to deny, as Discord's number"),
            "remove": flag("Remove the override"),
        }),
        &["channel_id", "target_id", "target"],
        |context, args| {
            let path = format!("/channels/{}/permissions/{}", s(args, "channel_id"), s(args, "target_id"));
            if on(args, "remove") {
                context.discord("DELETE", &path, &[], None)?;
            } else {
                let body = json!({
                    "type": if args["target"] == "role" { 0 } else { 1 },
                    "allow": given(args, "allow").unwrap_or("0"),
                    "deny": given(args, "deny").unwrap_or("0"),
                });
                context.discord("PUT", &path, &[], Some(body))?;
            }
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_create_invite",
        &moderated("Make an invite to a channel."),
        json!({
            "channel_id": channel(),
            "hours": count_or("How long it lasts; 0 for ever", 0, 168, 24),
            "max_uses": count_or("How many may use it; 0 for any number", 0, 100, 0),
            "temporary": flag("Members leave when they go offline unless given a role"),
        }),
        &["channel_id"],
        |context, args| {
            let body = json!({
                "max_age": number(args, "hours").unwrap_or(24) * 3600,
                "max_uses": number(args, "max_uses").unwrap_or(0),
                "temporary": on(args, "temporary"),
            });
            Ok(shape::invite(&context.discord("POST", &format!("/channels/{}/invites", s(args, "channel_id")), &[], Some(body))?))
        },
    );

    tools.add("discord_delete_invite", &moderated("Revoke an invite."), json!({ "code": text("The invite's code or link") }), &["code"], |context, args| {
        context.discord("DELETE", &format!("/invites/{}", invite_code(s(args, "code"))), &[], None)?;
        Ok(done(json!({})))
    });

    tools.add(
        "discord_delete_messages",
        "Delete several messages of one channel, one after another. The account's own need Your messages and reactions; others' need Moderate and manage servers.",
        json!({ "channel_id": channel(), "message_ids": list(message(), "The messages, at most 50", 50) }),
        &["channel_id", "message_ids"],
        |context, args| {
            let (mut deleted, mut failed) = (Vec::new(), Vec::new());
            for message in texts(args, "message_ids") {
                match context.discord("DELETE", &format!("/channels/{}/messages/{message}", s(args, "channel_id")), &[], None) {
                    Ok(_) => deleted.push(json!(message)),
                    Err(why) => failed.push(json!({ "message_id": message, "why": why })),
                }
            }
            Ok(tidy(json!({ "deleted": deleted, "failed": failed })))
        },
    );

    tools.add(
        "discord_manage_webhook",
        &moderated("List a channel's webhooks, create one, or delete one."),
        json!({ "channel_id": channel(), "create_name": short("Create a webhook with this name", 80), "delete_webhook_id": id("Delete this webhook") }),
        &["channel_id"],
        |context, args| {
            if let Some(hook) = given(args, "delete_webhook_id") {
                context.discord("DELETE", &format!("/webhooks/{hook}"), &[], None)?;
                return Ok(done(json!({ "deleted": hook })));
            }
            let hooks = format!("/channels/{}/webhooks", s(args, "channel_id"));
            if let Some(name) = given(args, "create_name") {
                return Ok(webhook(&context.discord("POST", &hooks, &[], Some(json!({ "name": name })))?));
            }
            Ok(json!({ "webhooks": items(&context.get(&hooks, &[])?).iter().map(webhook).collect::<Vec<_>>() }))
        },
    );

    tools.add(
        "discord_edit_server",
        &moderated("Change a server's name or description."),
        json!({ "server_id": server(), "name": short("A new name", 100), "description": short("A new description", 300) }),
        &["server_id"],
        |context, args| {
            let body = tidy(json!({ "name": args["name"], "description": args["description"] }));
            Ok(shape::server(&context.discord("PATCH", &format!("/guilds/{}", s(args, "server_id")), &[], Some(body))?))
        },
    );

    tools.add(
        "discord_manage_emoji",
        &moderated("Add an emoji to a server from an image on this computer, rename one, or delete one."),
        json!({
            "server_id": server(),
            "name": short("The emoji's name", 32),
            "file": text("The full path of a PNG, JPEG, GIF or WebP up to 256 KiB, to add"),
            "emoji_id": id("An emoji to rename or delete"),
            "delete": flag("Delete emoji_id"),
        }),
        &["server_id"],
        |context, args| {
            let emojis = format!("/guilds/{}/emojis", s(args, "server_id"));
            let named = |emoji: Value| json!({ "id": emoji["id"], "name": emoji["name"] });
            if let Some(emoji) = given(args, "emoji_id") {
                if on(args, "delete") {
                    context.discord("DELETE", &format!("{emojis}/{emoji}"), &[], None)?;
                    return Ok(done(json!({ "deleted": emoji })));
                }
                let name = given(args, "name").ok_or("Give name to rename an emoji.")?;
                return Ok(named(context.discord("PATCH", &format!("{emojis}/{emoji}"), &[], Some(json!({ "name": name })))?));
            }
            let (Some(file), Some(name)) = (given(args, "file"), given(args, "name")) else {
                return Err("Give name and file to add an emoji.".to_owned());
            };
            let kind = image_kind(file).ok_or("The image must be a PNG, JPEG, GIF or WebP.")?;
            let path = super::files::sendable(context, file)?;
            let size = fs::metadata(&path).ok().filter(fs::Metadata::is_file).ok_or_else(|| format!("There is no file at {file}."))?.len();
            if size > MAX_EMOJI as u64 {
                return Err("An emoji's image is at most 256 KiB.".to_owned());
            }
            let bytes = fs::read(&path).map_err(|error| format!("{file} cannot be read ({error})."))?;
            let image = format!("data:image/{kind};base64,{}", json::base64(&bytes));
            Ok(named(context.discord("POST", &emojis, &[], Some(json!({ "name": name, "image": image })))?))
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_is_known_by_its_name() {
        assert_eq!(image_kind("C:\\pics\\Party.PNG"), Some("png"));
        assert_eq!(image_kind("a.b/photo.jpg"), Some("jpeg"));
        assert_eq!(image_kind("spin.webp"), Some("webp"));
        assert_eq!(image_kind("notes.txt"), None);
        assert_eq!(image_kind("png"), None);
    }

    #[test]
    fn a_webhook_shows_its_link_only_when_it_has_one() {
        let hook = json!({ "id": "5", "name": "Feed", "channel_id": "7", "token": "t", "user": { "id": "9", "username": "maker" } });
        assert_eq!(webhook(&hook)["url"], "https://discord.com/api/webhooks/5/t");
        assert!(webhook(&json!({ "id": "5", "name": "Feed" })).get("url").is_none());
    }
}
