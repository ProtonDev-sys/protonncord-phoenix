//! Servers, and the account's notifications and read marks.

use super::{Tools, done, given, invite_code, mute_settings, number, on, s, search, server_of, texts};
use crate::{
    json::{items, merged, tidy},
    schema::{channel, count, count_or, described, flag, id, list, message, server, short, text, user},
    shape, time,
};
use serde_json::{Value, json};

/// The list in `value`, each item through `shape`.
fn shaped(value: &Value, shape: impl Fn(&Value) -> Value) -> Vec<Value> {
    items(value).iter().map(shape).collect()
}

pub(super) fn add(tools: &mut Tools) {
    tools.add(
        "discord_list_servers",
        "The servers the account is in, with member counts. Never their members or messages.",
        json!({}),
        &[],
        |context, _| Ok(json!({ "servers": shaped(&context.get("/users/@me/guilds", &[("with_counts", json!(true))])?, shape::server) })),
    );

    tools.add(
        "discord_get_server",
        "One server: description, owner, counts, features and its special channels.",
        json!({ "server_id": server() }),
        &["server_id"],
        |context, args| Ok(shape::server(&context.get(&format!("/guilds/{}", s(args, "server_id")), &[("with_counts", json!(true))])?)),
    );

    tools.add(
        "discord_list_server_channels",
        "A server's channels in the order Discord shows them, grouped under their categories, with when each last had a message.",
        json!({ "server_id": server() }),
        &["server_id"],
        |context, args| {
            let mut channels = items(&context.get(&format!("/guilds/{}/channels", s(args, "server_id")), &[])?).to_vec();
            channels.sort_by_key(|channel| channel["position"].as_i64().unwrap_or(0));
            let within = |parent: &Value| -> Vec<Value> {
                channels.iter().filter(|channel| channel["type"] != 4 && channel["parent_id"] == *parent).map(shape::channel).collect()
            };
            let categories: Vec<Value> = channels
                .iter()
                .filter(|channel| channel["type"] == 4)
                .map(|category| json!({ "id": category["id"], "name": category["name"], "channels": within(&category["id"]) }))
                .collect();
            Ok(json!({ "uncategorised": within(&Value::Null), "categories": categories }))
        },
    );

    tools.add("discord_list_server_roles", "A server's roles, highest first.", json!({ "server_id": server() }), &["server_id"], |context, args| {
        let mut roles = items(&context.get(&format!("/guilds/{}/roles", s(args, "server_id")), &[])?).to_vec();
        roles.sort_by_key(|role| std::cmp::Reverse(role["position"].as_i64().unwrap_or(0)));
        Ok(json!({ "roles": roles.iter().map(shape::role).collect::<Vec<_>>() }))
    });

    tools.add("discord_list_server_emojis", "A server's own emojis and stickers.", json!({ "server_id": server() }), &["server_id"], |context, args| {
        let server = s(args, "server_id");
        let emojis = context.get(&format!("/guilds/{server}/emojis"), &[])?;
        // A server's stickers are not always shown to its members.
        let stickers = context.get(&format!("/guilds/{server}/stickers"), &[]).unwrap_or(Value::Null);
        Ok(json!({
            "emojis": shaped(&emojis, |emoji| {
                let animated = emoji["animated"] == true;
                let (name, id) = (emoji["name"].as_str().unwrap_or_default(), emoji["id"].as_str().unwrap_or_default());
                tidy(json!({ "id": id, "name": name, "animated": animated, "use_as": format!("<{}:{name}:{id}>", if animated { "a" } else { "" }) }))
            }),
            "stickers": shaped(&stickers, |sticker| tidy(json!({ "id": sticker["id"], "name": sticker["name"], "description": sticker["description"] }))),
        }))
    });

    tools.add(
        "discord_list_server_members",
        "Members of a server. With query, Discord searches names (needs a server the account may search); without it, or where Discord refuses, the members Discord has already sent this client: the ones in view, recent authors. A large server is never complete.",
        json!({ "server_id": server(), "query": short("The start of a name or nickname", 100), "limit": count_or("How many", 1, 1000, 100) }),
        &["server_id"],
        |context, args| {
            let server = s(args, "server_id");
            let limit = number(args, "limit").unwrap_or(100);
            if let Some(query) = given(args, "query") {
                let asked = [("query", json!(query)), ("limit", json!(limit))];
                let (status, body) = context.raw("GET", &format!("/guilds/{server}/members/search"), &asked, None)?;
                if status < 400 && body.is_array() {
                    return Ok(json!({ "source": "discord_search", "members": shaped(&body, shape::member) }));
                }
            }
            let known = context.bridge("members", json!({ "channel": server }))?;
            let wanted = given(args, "query").map(str::to_lowercase);
            let members: Vec<Value> = items(&known)
                .iter()
                .filter(|member| match &wanted {
                    Some(wanted) => member["name"].as_str().is_some_and(|name| name.to_lowercase().contains(wanted)),
                    None => true,
                })
                .take(limit as usize)
                .map(|member| tidy(json!({ "id": member["id"], "name": member["name"], "bot": member["bot"] == true, "roles": member["roles"] })))
                .collect();
            Ok(json!({ "source": "known_to_this_client", "complete": false, "members": members }))
        },
    );

    tools.add(
        "discord_get_member",
        "One member of a server: nickname, roles, when they joined, any timeout.",
        json!({ "server_id": server(), "user_id": user() }),
        &["server_id", "user_id"],
        |context, args| Ok(shape::member(&context.get(&format!("/guilds/{}/members/{}", s(args, "server_id"), s(args, "user_id")), &[])?)),
    );

    tools.add(
        "discord_list_conversation_members",
        "Who is in a DM, a group DM, or, as far as this client has been sent them, a server channel.",
        json!({ "channel_id": channel() }),
        &["channel_id"],
        |context, args| Ok(json!({ "members": context.bridge("members", json!({ "channel": args["channel_id"] }))? })),
    );

    tools.add(
        "discord_list_threads",
        "A channel's threads, or a forum's posts: the active ones, or the archived ones.",
        json!({
            "channel_id": channel(),
            "archived": flag("List archived threads instead of active ones"),
            "limit": count_or("How many", 1, 25, 25),
            "offset": count("Skip this many", 0, 10000),
        }),
        &["channel_id"],
        |context, args| {
            let query = [
                ("archived", json!(on(args, "archived"))),
                ("sort_by", json!("last_message_time")),
                ("sort_order", json!("desc")),
                ("limit", json!(number(args, "limit").unwrap_or(25))),
                ("offset", args["offset"].clone()),
            ];
            let found = context.get(&format!("/channels/{}/threads/search", s(args, "channel_id")), &query)?;
            Ok(json!({ "threads": shaped(&found["threads"], shape::channel), "more": found["has_more"] == true }))
        },
    );

    tools.add("discord_list_server_events", "A server's scheduled events.", json!({ "server_id": server() }), &["server_id"], |context, args| {
        let events = context.get(&format!("/guilds/{}/scheduled-events", s(args, "server_id")), &[("with_user_count", json!(true))])?;
        Ok(json!({
            "events": shaped(&events, |event| {
                let status = match event["status"].as_u64() {
                    Some(1) => "scheduled",
                    Some(2) => "active",
                    Some(3) => "completed",
                    Some(4) => "cancelled",
                    _ => "",
                };
                tidy(json!({
                    "id": event["id"], "name": event["name"], "description": event["description"],
                    "starts": event["scheduled_start_time"], "ends": event["scheduled_end_time"], "channel_id": event["channel_id"],
                    "place": event["entity_metadata"]["location"], "interested": event["user_count"], "status": status,
                }))
            }),
        }))
    });

    tools.add(
        "discord_get_invite",
        "What an invite leads to, without joining: the server, the channel, member counts.",
        json!({ "code": text("The invite's code or its link") }),
        &["code"],
        |context, args| {
            let query = [("with_counts", json!(true)), ("with_expiration", json!(true))];
            Ok(shape::invite(&context.get(&format!("/invites/{}", invite_code(s(args, "code"))), &query)?))
        },
    );

    tools.add(
        "discord_list_server_invites",
        "A server's invites and how often each was used. The account needs Manage Server there.",
        json!({ "server_id": server() }),
        &["server_id"],
        |context, args| Ok(json!({ "invites": shaped(&context.get(&format!("/guilds/{}/invites", s(args, "server_id")), &[])?, shape::invite) })),
    );

    tools.add(
        "discord_get_audit_log",
        "A server's audit log: who did what. The account needs View Audit Log there.",
        json!({
            "server_id": server(),
            "user_id": described(user(), "Only what this user did"),
            "action_type": count("Only this kind of action, by Discord's number", 1, 200),
            "limit": count_or("How many", 1, 100, 50),
            "before": id("Only entries older than this entry"),
        }),
        &["server_id"],
        |context, args| {
            let query = [
                ("user_id", args["user_id"].clone()),
                ("action_type", args["action_type"].clone()),
                ("limit", json!(number(args, "limit").unwrap_or(50))),
                ("before", args["before"].clone()),
            ];
            let log = context.get(&format!("/guilds/{}/audit-logs", s(args, "server_id")), &query)?;
            let users = items(&log["users"]);
            Ok(json!({
                "entries": shaped(&log["audit_log_entries"], |entry| {
                    let by = users.iter().find(|user| user["id"] == entry["user_id"]).map_or_else(|| entry["user_id"].clone(), shape::user);
                    tidy(json!({
                        "id": entry["id"], "at": entry["id"].as_str().and_then(time::snowflake_time), "action_type": entry["action_type"], "by": by,
                        "target_id": entry["target_id"], "reason": entry["reason"], "changes": entry["changes"], "options": entry["options"],
                    }))
                }),
            }))
        },
    );

    tools.add(
        "discord_list_bans",
        "Who is banned from a server. The account needs Ban Members there.",
        json!({ "server_id": server(), "limit": count_or("How many", 1, 1000, 100) }),
        &["server_id"],
        |context, args| {
            let bans = context.get(&format!("/guilds/{}/bans", s(args, "server_id")), &[("limit", json!(number(args, "limit").unwrap_or(100)))])?;
            Ok(json!({ "bans": shaped(&bans, |ban| tidy(merged(shape::user(&ban["user"]), json!({ "reason": ban["reason"] })))) }))
        },
    );

    tools.add(
        "discord_list_server_activity",
        "How much the account uses each server: how many messages it has written there and when it last did. One search per server, so ask for a few at a time; servers it never wrote in show 0.",
        json!({ "server_ids": list(server(), "The servers to look at; leave out for the first 15 in the list", 25) }),
        &[],
        |context, args| {
            let me = context.get("/users/@me", &[])?;
            let all = context.get("/users/@me/guilds", &[])?;
            let asked = texts(args, "server_ids");
            let wanted: Vec<&Value> = if asked.is_empty() {
                items(&all).iter().take(15).collect()
            } else {
                items(&all).iter().filter(|server| server["id"].as_str().is_some_and(|id| asked.iter().any(|asked| asked == id))).collect()
            };
            let mut activity = Vec::new();
            for server in wanted {
                let found = search(context, &json!({ "server_id": server["id"], "author_ids": [me["id"]], "limit": 1 }));
                let (found, failed) = match found {
                    Ok(found) => (found, Value::Null),
                    Err(error) => (Value::Null, json!(error)),
                };
                activity.push(tidy(json!({
                    "id": server["id"], "name": server["name"], "messages_written": found["total"],
                    "last_written": found["messages"][0]["sent"], "could_not_search": failed,
                })));
            }
            Ok(json!({ "servers": activity, "of": items(&all).len() }))
        },
    );

    // --- notifications and read marks

    let muting = |what: Value| {
        merged(what, json!({ "muted": flag("true to mute, false to unmute"), "minutes": count("Mute for this long; leave out for until unmuted", 1, 43200) }))
    };

    tools.add(
        "discord_mute_server",
        "Mute or unmute a server for the account. Needs Organise.",
        muting(json!({ "server_id": server() })),
        &["server_id", "muted"],
        |context, args| {
            let settings = mute_settings(on(args, "muted"), number(args, "minutes"));
            context.discord("PATCH", &format!("/users/@me/guilds/{}/settings", s(args, "server_id")), &[], Some(settings))?;
            Ok(done(json!({ "muted": on(args, "muted") })))
        },
    );

    tools.add(
        "discord_mute_channel",
        "Mute or unmute one channel, DM or group DM for the account. Needs Organise.",
        muting(json!({ "channel_id": channel() })),
        &["channel_id", "muted"],
        |context, args| {
            let channel = s(args, "channel_id");
            // A DM's settings are kept with those of no server.
            let server = server_of(context, channel)?.unwrap_or_else(|| "@me".to_owned());
            let mut overrides = serde_json::Map::new();
            overrides.insert(channel.to_owned(), mute_settings(on(args, "muted"), number(args, "minutes")));
            context.discord("PATCH", &format!("/users/@me/guilds/{server}/settings"), &[], Some(json!({ "channel_overrides": overrides })))?;
            Ok(done(json!({ "muted": on(args, "muted") })))
        },
    );

    tools.add(
        "discord_mark_read",
        "Mark a channel as read up to a message, or up to its newest. Needs Organise.",
        json!({ "channel_id": channel(), "message_id": described(message(), "Read up to this message; leave out for the newest") }),
        &["channel_id"],
        |context, args| {
            let channel = s(args, "channel_id");
            let up_to = match given(args, "message_id") {
                Some(message) => Some(message.to_owned()),
                None => context.get(&format!("/channels/{channel}"), &[])?["last_message_id"].as_str().map(str::to_owned),
            };
            let Some(up_to) = up_to else {
                return Ok(done(json!({ "nothing_to_read": true })));
            };
            context.discord("POST", &format!("/channels/{channel}/messages/{up_to}/ack"), &[], Some(json!({ "token": null })))?;
            Ok(done(json!({ "read_up_to": up_to })))
        },
    );

    tools.add("discord_mark_server_read", "Mark everything in a server as read. Needs Organise.", json!({ "server_id": server() }), &["server_id"], |context, args| {
        context.discord("POST", &format!("/guilds/{}/ack", s(args, "server_id")), &[], Some(json!({})))?;
        Ok(done(json!({})))
    });

    tools.add(
        "discord_get_mentions",
        "The account's recent mentions, newest first: the inbox's Mentions tab.",
        json!({
            "limit": count_or("How many", 1, 100, 25),
            "server_id": described(server(), "Only mentions in this server"),
            "include_roles": flag("Count mentions of the account's roles; default true"),
            "include_everyone": flag("Count @everyone and @here; default true"),
            "before": described(message(), "Only mentions older than this message"),
        }),
        &[],
        |context, args| {
            let query = [
                ("limit", json!(number(args, "limit").unwrap_or(25))),
                ("guild_id", args["server_id"].clone()),
                ("roles", json!(args["include_roles"] != false)),
                ("everyone", json!(args["include_everyone"] != false)),
                ("before", args["before"].clone()),
            ];
            Ok(json!({ "mentions": shaped(&context.get("/users/@me/mentions", &query)?, shape::message) }))
        },
    );
}
