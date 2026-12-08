//! The connection and the account.

use super::{Tools, done, given, number, s};
use crate::{
    json::{each, merged, tidy},
    schema::{choice, count, described, server, short, text, user},
    shape, time,
};
use serde_json::{Value, json};

pub(super) fn add(tools: &mut Tools) {
    tools.add(
        "discord_connection_status",
        "Check that Discord is running with DiscordMCP on, which account is signed in, and which kinds of action the user has switched on for tools. Call this first when anything fails.",
        json!({}),
        &[],
        |context, _| {
            let status = context.bridge("status", json!({}))?;
            let mut account = Value::Null;
            if status["signed_in"] == true && status["allowed"]["read"] == true {
                account = context.get("/users/@me", &[]).map(|me| shape::user(&me)).unwrap_or(Value::Null);
            }
            if account.is_null() {
                account = status["account"].clone();
            }
            let about = json!({
                "server": crate::VERSION,
                "account": account,
                "notes": [
                    "Tools act as the user's own account. A kind of action that is off is refused; tell the user rather than work around it.",
                    "While Ping people is off, nothing sent mentions anyone.",
                    "Conversations the user protects with Secure Messaging read as encrypted envelopes and cannot be written to.",
                    "Not possible: joining voice, reading who is online without subscribing to presence_update, running slash commands, anything about sign-in, security or payments.",
                ],
            });
            Ok(merged(status, about))
        },
    );

    tools.add(
        "discord_get_me",
        "The signed-in account: name, username, bio and Nitro tier. Never its email or phone number.",
        json!({}),
        &[],
        |context, _| {
            let me = context.get("/users/@me", &[])?;
            let nitro = match me["premium_type"].as_u64() {
                Some(1) => "classic",
                Some(2) => "nitro",
                Some(3) => "basic",
                _ => "",
            };
            let about = json!({
                "bio": me["bio"],
                "pronouns": me["pronouns"],
                "nitro": nitro,
                "created": me["id"].as_str().and_then(time::snowflake_time),
            });
            Ok(tidy(merged(shape::user(&me), about)))
        },
    );

    tools.add(
        "discord_get_user",
        "A user's profile: names, bio, pronouns, badges, linked accounts they show, and the servers and friends you share.",
        json!({ "user_id": user(), "server_id": described(server(), "A server to also get their profile and roles in") }),
        &["user_id"],
        |context, args| {
            let id = s(args, "user_id");
            let query = [
                ("with_mutual_guilds", json!(true)),
                ("with_mutual_friends", json!(true)),
                ("with_mutual_friends_count", json!(true)),
                ("guild_id", args["server_id"].clone()),
            ];
            let (status, body) = context.raw("GET", &format!("/users/{id}/profile"), &query, None)?;
            if status >= 400 {
                // A profile Discord will not show still has a name.
                return Ok(shape::user(&context.get(&format!("/users/{id}"), &[])?));
            }
            let bio = if body["user_profile"]["bio"].is_null() { &body["user"]["bio"] } else { &body["user_profile"]["bio"] };
            let in_server = if body["guild_member"].is_object() {
                let mut member = body["guild_member"].clone();
                member["user"] = Value::Null;
                tidy(shape::member(&member))
            } else {
                Value::Null
            };
            let about = json!({
                "bio": bio,
                "pronouns": body["user_profile"]["pronouns"],
                "created": time::snowflake_time(id),
                "nitro_since": body["premium_since"],
                "badges": each(&body["badges"], |badge| badge["description"].clone()),
                "linked_accounts": each(&body["connected_accounts"], |account| {
                    json!({ "type": account["type"], "name": account["name"], "verified": account["verified"] == true })
                }),
                "mutual_servers": each(&body["mutual_guilds"], |server| tidy(json!({ "id": server["id"], "nickname": server["nick"] }))),
                "mutual_friends": each(&body["mutual_friends"], shape::user),
                "mutual_friend_count": body["mutual_friends_count"],
                "in_server": in_server,
                "server_bio": body["guild_member_profile"]["bio"],
            });
            Ok(tidy(merged(shape::user(&body["user"]), about)))
        },
    );

    tools.add(
        "discord_set_status",
        "Set the account's status. Needs Organise.",
        json!({ "status": choice(&["online", "idle", "dnd", "invisible"]) }),
        &["status"],
        |context, args| {
            context.discord("PATCH", "/users/@me/settings", &[], Some(json!({ "status": args["status"] })))?;
            Ok(done(json!({ "status": args["status"] })))
        },
    );

    tools.add(
        "discord_set_custom_status",
        "Set or clear the account's custom status line. Needs Organise.",
        json!({
            "text": short("The status text; leave out to clear it", 128),
            "emoji": text("An emoji character to show before it"),
            "expires_in_minutes": count("Clear it after this long", 1, 10080),
        }),
        &[],
        |context, args| {
            let custom = if given(args, "text").is_some() || given(args, "emoji").is_some() {
                json!({
                    "text": s(args, "text"),
                    "emoji_name": given(args, "emoji"),
                    "emoji_id": null,
                    "expires_at": number(args, "expires_in_minutes").map(|minutes| time::iso(time::now() + minutes * 60_000)),
                })
            } else {
                Value::Null
            };
            context.discord("PATCH", "/users/@me/settings", &[], Some(json!({ "custom_status": custom })))?;
            let shown = if custom.is_null() {
                Value::Null
            } else {
                tidy(json!({ "text": custom["text"], "emoji": custom["emoji_name"], "expires": custom["expires_at"] }))
            };
            Ok(done(json!({ "custom_status": shown })))
        },
    );
}
