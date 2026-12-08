//! Friends, notes, and the account's own place in servers.

use super::{Tools, done, given, invite_code, s};
use crate::{
    bridge::refusal,
    json::items,
    schema::{choice_or, server, short, text, user},
    shape,
};
use serde_json::{Value, json};

pub(super) fn add(tools: &mut Tools) {
    tools.add(
        "discord_list_friends",
        "The account's friends, blocked users and pending friend requests.",
        json!({ "kind": choice_or(&["friend", "blocked", "incoming_request", "outgoing_request", "all"], "friend") }),
        &[],
        |context, args| {
            let kind = given(args, "kind").unwrap_or("friend");
            let people: Vec<Value> = items(&context.get("/users/@me/relationships", &[])?)
                .iter()
                .map(shape::relationship)
                .filter(|person| kind == "all" || person["relationship"] == kind)
                .collect();
            Ok(json!({ "people": people }))
        },
    );

    tools.add(
        "discord_send_friend_request",
        "Send a friend request by username or user ID, or accept the one they sent. Needs Friends and DMs.",
        json!({ "username": text("Their username, without @"), "user_id": user() }),
        &[],
        |context, args| {
            if let Some(user) = given(args, "user_id") {
                context.discord("PUT", &format!("/users/@me/relationships/{user}"), &[], Some(json!({})))?;
            } else if let Some(username) = given(args, "username") {
                let body = json!({ "username": username.trim().trim_start_matches('@'), "discriminator": null });
                context.discord("POST", "/users/@me/relationships", &[], Some(body))?;
            } else {
                return Err("Give username or user_id.".to_owned());
            }
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_remove_friend",
        "Remove a friend, decline or cancel a friend request, or unblock a user. Needs Friends and DMs.",
        json!({ "user_id": user() }),
        &["user_id"],
        |context, args| {
            context.discord("DELETE", &format!("/users/@me/relationships/{}", s(args, "user_id")), &[], None)?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_block_user",
        "Block a user. discord_remove_friend unblocks. Needs Friends and DMs.",
        json!({ "user_id": user() }),
        &["user_id"],
        |context, args| {
            context.discord("PUT", &format!("/users/@me/relationships/{}", s(args, "user_id")), &[], Some(json!({ "type": 2 })))?;
            Ok(done(json!({})))
        },
    );

    tools.add("discord_get_note", "The private note the user keeps on someone.", json!({ "user_id": user() }), &["user_id"], |context, args| {
        let (status, body) = context.raw("GET", &format!("/users/@me/notes/{}", s(args, "user_id")), &[], None)?;
        // No note is answered as not found.
        if status == 404 {
            return Ok(json!({ "note": "" }));
        }
        if status >= 400 {
            return Err(refusal(status, &body));
        }
        Ok(json!({ "note": body["note"].as_str().unwrap_or_default() }))
    });

    tools.add(
        "discord_set_note",
        "Write the private note the user keeps on someone; empty clears it. Needs Organise.",
        json!({ "user_id": user(), "note": short("The note", 256) }),
        &["user_id", "note"],
        |context, args| {
            context.discord("PUT", &format!("/users/@me/notes/{}", s(args, "user_id")), &[], Some(json!({ "note": args["note"] })))?;
            Ok(done(json!({})))
        },
    );

    // --- membership

    tools.add(
        "discord_set_nickname",
        "Set the account's own nickname in a server; empty clears it. Needs Organise.",
        json!({ "server_id": server(), "nickname": short("The nickname", 32) }),
        &["server_id", "nickname"],
        |context, args| {
            context.discord("PATCH", &format!("/guilds/{}/members/@me", s(args, "server_id")), &[], Some(json!({ "nick": given(args, "nickname") })))?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_join_server",
        "Join a server through an invite. Needs Join and leave servers. Discord often wants a captcha for this, which only the user can solve.",
        json!({ "invite": text("The invite's code or link") }),
        &["invite"],
        |context, args| Ok(shape::invite(&context.discord("POST", &format!("/invites/{}", invite_code(s(args, "invite"))), &[], Some(json!({})))?)),
    );

    tools.add(
        "discord_leave_server",
        "Leave a server. Needs Join and leave servers. It cannot be undone without a new invite.",
        json!({ "server_id": server() }),
        &["server_id"],
        |context, args| {
            context.discord("DELETE", &format!("/users/@me/guilds/{}", s(args, "server_id")), &[], Some(json!({ "lurking": false })))?;
            Ok(done(json!({ "left": args["server_id"] })))
        },
    );
}
