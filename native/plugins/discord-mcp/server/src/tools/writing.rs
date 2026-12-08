//! Writing: messages, reactions, pins, threads and polls.

use super::{Tools, dm_channel, done, emoji_path, given, number, on, s, send_message, with};
use crate::{
    json::{each, items, tidy},
    schema::{channel, count_or, described, flag, id, list, message, short, text, user},
    shape, time,
};
use serde_json::{Value, json};

/// What every tool that sends a message takes.
fn send_options() -> Value {
    json!({
        "content": short("The message's text, in Discord's Markdown", 4000),
        "reply_to_message_id": id("A message in the same channel to reply to"),
        "mention_replied_user": flag("Ping the author of the message replied to. Needs Ping people on"),
        "files": list(text("The full path of a file on this computer"), "Files to attach, at most 10", 10),
        "spoiler_files": flag("Hide the files behind a spoiler"),
        "sticker_ids": list(id("A sticker's ID"), "Stickers to send, at most 3", 3),
        "silent": flag("Send without a notification, like @silent"),
        "tts": flag("Read the message aloud to those in the channel"),
    })
}

fn emoji() -> Value {
    text("An emoji: the character itself, or name:id for a server's own")
}

fn message_path(args: &Value) -> String {
    format!("/channels/{}/messages/{}", s(args, "channel_id"), s(args, "message_id"))
}

fn delete_message(context: &crate::Context, args: &Value) -> Result<Value, String> {
    context.discord("DELETE", &message_path(args), &[], None)?;
    Ok(done(json!({ "deleted": args["message_id"] })))
}

/// Where a reaction is said to come from, as Discord's client says it.
fn reacting() -> [(&'static str, Value); 2] {
    [("location", json!("Message")), ("type", json!(0))]
}

pub(super) fn add(tools: &mut Tools) {
    tools.add(
        "discord_send_message",
        "Send a message as the user: text, a reply, files from this computer, stickers. Needs Send messages. Nothing sent mentions anyone unless the user turned Ping people on.",
        with(json!({ "channel_id": channel() }), send_options()),
        &["channel_id"],
        |context, args| send_message(context, s(args, "channel_id"), args),
    );

    tools.add(
        "discord_send_dm",
        "Send a message to a user by their ID, opening the DM if there is none. Needs Send messages and Friends and DMs.",
        with(json!({ "user_id": user() }), send_options()),
        &["user_id"],
        |context, args| {
            let dm = dm_channel(context, s(args, "user_id"))?;
            let channel = dm["id"].as_str().ok_or("Discord did not open the DM.")?;
            send_message(context, channel, args)
        },
    );

    tools.add(
        "discord_edit_message",
        "Change the text of a message the account wrote. Needs Your messages and reactions.",
        json!({ "channel_id": channel(), "message_id": message(), "content": short("The new text", 4000) }),
        &["channel_id", "message_id", "content"],
        |context, args| Ok(shape::message(&context.discord("PATCH", &message_path(args), &[], Some(json!({ "content": args["content"] })))?)),
    );

    tools.add(
        "discord_delete_message",
        "Delete a message. The account's own needs Your messages and reactions; anyone else's needs Moderate and manage servers, and the permission in that server.",
        json!({ "channel_id": channel(), "message_id": message() }),
        &["channel_id", "message_id"],
        delete_message,
    );

    tools.add(
        "discord_delete_own_message",
        "Delete a message the account wrote. Needs Your messages and reactions.",
        json!({ "channel_id": channel(), "message_id": message() }),
        &["channel_id", "message_id"],
        delete_message,
    );

    tools.add(
        "discord_forward_message",
        "Forward a message to another channel, as Discord's Forward does, with an optional comment after it. Needs Send messages.",
        json!({
            "channel_id": described(channel(), "The channel the message is in"),
            "message_id": message(),
            "to_channel_id": described(channel(), "Where to forward it"),
            "comment": short("A message of your own to send after it", 4000),
        }),
        &["channel_id", "message_id", "to_channel_id"],
        |context, args| {
            let to = s(args, "to_channel_id");
            let body = json!({
                "content": "",
                "nonce": time::nonce(),
                "message_reference": { "type": 1, "channel_id": args["channel_id"], "message_id": args["message_id"] },
            });
            let forwarded = context.discord("POST", &format!("/channels/{to}/messages"), &[], Some(body))?;
            let comment = match given(args, "comment") {
                Some(comment) => send_message(context, to, &json!({ "content": comment }))?,
                None => Value::Null,
            };
            Ok(tidy(json!({ "forwarded": shape::message(&forwarded), "comment": comment })))
        },
    );

    tools.add(
        "discord_add_reaction",
        "React to a message as the user. Needs Your messages and reactions.",
        json!({ "channel_id": channel(), "message_id": message(), "emoji": emoji() }),
        &["channel_id", "message_id", "emoji"],
        |context, args| {
            context.discord("PUT", &format!("{}/reactions/{}/@me", message_path(args), emoji_path(s(args, "emoji"))), &reacting(), None)?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_remove_reaction",
        "Take the user's own reaction off a message; or with user_id someone else's, or with all every reaction of that emoji (both need Moderate and manage servers).",
        json!({
            "channel_id": channel(),
            "message_id": message(),
            "emoji": emoji(),
            "user_id": described(user(), "Whose reaction; leave out for the user's own"),
            "all": flag("Remove everyone's reactions of this emoji"),
        }),
        &["channel_id", "message_id", "emoji"],
        |context, args| {
            let base = format!("{}/reactions/{}", message_path(args), emoji_path(s(args, "emoji")));
            let path = if on(args, "all") { base } else { format!("{base}/{}", given(args, "user_id").unwrap_or("@me")) };
            context.discord("DELETE", &path, &reacting(), None)?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_pin_message",
        "Pin or unpin a message. Needs Your messages and reactions, and in a server the permission to pin.",
        json!({ "channel_id": channel(), "message_id": message(), "pinned": flag("true to pin (the default), false to unpin") }),
        &["channel_id", "message_id"],
        |context, args| {
            let pinned = args["pinned"] != false;
            let path = format!("/channels/{}/pins/{}", s(args, "channel_id"), s(args, "message_id"));
            context.discord(if pinned { "PUT" } else { "DELETE" }, &path, &[], None)?;
            Ok(done(json!({ "pinned": pinned })))
        },
    );

    tools.add(
        "discord_start_typing",
        "Show the user as typing in a channel for about ten seconds. Needs Send messages.",
        json!({ "channel_id": channel() }),
        &["channel_id"],
        |context, args| {
            context.discord("POST", &format!("/channels/{}/typing", s(args, "channel_id")), &[], None)?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_create_thread",
        "Start a thread from a message or on its own, or a post in a forum. Needs Send messages.",
        json!({
            "channel_id": channel(),
            "name": short("The thread's or post's name", 100),
            "message_id": described(message(), "Start the thread from this message"),
            "content": short("The first message; needed for a forum post", 4000),
            "private": flag("A private thread"),
            "auto_archive_minutes": { "type": "integer", "enum": [60, 1440, 4320, 10080], "description": "Archive it after this long without a message; 4320 if left out" },
            "tag_ids": list(id("A forum tag's ID"), "Tags for a forum post", 5),
        }),
        &["channel_id", "name"],
        |context, args| {
            let channel = s(args, "channel_id");
            let archive = number(args, "auto_archive_minutes").unwrap_or(4320);
            if let Some(message) = given(args, "message_id") {
                let body = json!({ "name": args["name"], "auto_archive_duration": archive, "location": "Message" });
                return Ok(shape::channel(&context.discord("POST", &format!("/channels/{channel}/messages/{message}/threads"), &[], Some(body))?));
            }
            let threads = format!("/channels/{channel}/threads");
            let parent = context.get(&format!("/channels/{channel}"), &[])?;
            // A forum or a media channel: a post is a thread with its first message.
            if parent["type"] == 15 || parent["type"] == 16 {
                let Some(content) = given(args, "content") else {
                    return Err("A forum post needs content for its first message.".to_owned());
                };
                let tags = if args["tag_ids"].is_array() { args["tag_ids"].clone() } else { json!([]) };
                let body = json!({ "name": args["name"], "auto_archive_duration": archive, "applied_tags": tags, "message": { "content": content } });
                return Ok(shape::channel(&context.discord("POST", &threads, &[("use_nested_fields", json!(true))], Some(body))?));
            }
            let body = json!({
                "name": args["name"],
                "type": if on(args, "private") { 12 } else { 11 },
                "auto_archive_duration": archive,
                "location": "Thread Browser Toolbar",
            });
            let thread = context.discord("POST", &threads, &[], Some(body))?;
            if let (Some(content), Some(id)) = (given(args, "content"), thread["id"].as_str()) {
                send_message(context, id, &json!({ "content": content }))?;
            }
            Ok(shape::channel(&thread))
        },
    );

    tools.add(
        "discord_join_thread",
        "Join or leave a thread. Needs Organise.",
        json!({ "channel_id": described(channel(), "The thread's ID"), "leave": flag("Leave it instead") }),
        &["channel_id"],
        |context, args| {
            let leave = on(args, "leave");
            context.discord(if leave { "DELETE" } else { "PUT" }, &format!("/channels/{}/thread-members/@me", s(args, "channel_id")), &[], None)?;
            Ok(done(json!({ "joined": !leave })))
        },
    );

    tools.add(
        "discord_create_poll",
        "Post a poll. Needs Send messages.",
        json!({
            "channel_id": channel(),
            "question": short("The question", 300),
            "answers": list(short("An answer", 55), "2 to 10 answers", 10),
            "hours": count_or("How long it runs", 1, 768, 24),
            "multiple_choice": flag("Let people pick several answers"),
            "content": short("Text to send with it", 4000),
        }),
        &["channel_id", "question", "answers"],
        |context, args| {
            let answers: Vec<Value> = items(&args["answers"]).iter().map(|answer| json!({ "poll_media": { "text": answer } })).collect();
            if answers.len() < 2 {
                return Err("A poll needs at least 2 answers.".to_owned());
            }
            let body = json!({
                "content": s(args, "content"),
                "nonce": time::nonce(),
                "poll": {
                    "question": { "text": args["question"] },
                    "answers": answers,
                    "duration": number(args, "hours").unwrap_or(24),
                    "allow_multiselect": on(args, "multiple_choice"),
                    "layout_type": 1,
                },
            });
            Ok(shape::message(&context.discord("POST", &format!("/channels/{}/messages", s(args, "channel_id")), &[], Some(body))?))
        },
    );

    let poll = |what: &str| json!({ "type": "integer", "description": what });

    tools.add(
        "discord_vote_poll",
        "Vote in a poll, or with no answers take the vote back. Needs Your messages and reactions.",
        json!({ "channel_id": channel(), "message_id": message(), "answer_ids": list(poll("An answer's ID"), "The answers' IDs from the poll, as read", 10) }),
        &["channel_id", "message_id", "answer_ids"],
        |context, args| {
            let answers: Vec<String> = items(&args["answer_ids"]).iter().map(ToString::to_string).collect();
            let path = format!("/channels/{}/polls/{}/answers/@me", s(args, "channel_id"), s(args, "message_id"));
            context.discord("PUT", &path, &[], Some(json!({ "answer_ids": answers })))?;
            Ok(done(json!({})))
        },
    );

    tools.add(
        "discord_end_poll",
        "End a poll the account posted now. Needs Your messages and reactions.",
        json!({ "channel_id": channel(), "message_id": message() }),
        &["channel_id", "message_id"],
        |context, args| {
            let path = format!("/channels/{}/polls/{}/expire", s(args, "channel_id"), s(args, "message_id"));
            Ok(shape::message(&context.discord("POST", &path, &[], None)?))
        },
    );

    tools.add(
        "discord_get_poll_voters",
        "Who voted for one answer of a poll.",
        json!({ "channel_id": channel(), "message_id": message(), "answer_id": poll("The answer's ID from the poll, as read"), "limit": count_or("How many", 1, 100, 50) }),
        &["channel_id", "message_id", "answer_id"],
        |context, args| {
            let path = format!("/channels/{}/polls/{}/answers/{}", s(args, "channel_id"), s(args, "message_id"), args["answer_id"]);
            let voters = context.get(&path, &[("limit", json!(number(args, "limit").unwrap_or(50)))])?;
            Ok(json!({ "voters": items(&voters["users"]).iter().map(shape::user).collect::<Vec<_>>() }))
        },
    );

    tools.add(
        "discord_list_commands",
        "The slash commands of the apps in a channel, to tell the user what exists. A tool cannot run them.",
        json!({ "channel_id": channel(), "query": short("The start of a command's name", 32), "limit": count_or("How many", 1, 25, 10) }),
        &["channel_id"],
        |context, args| {
            let query = [
                ("type", json!(1)),
                ("query", args["query"].clone()),
                ("limit", json!(number(args, "limit").unwrap_or(10))),
                ("include_applications", json!(true)),
            ];
            let found = context.get(&format!("/channels/{}/application-commands/search", s(args, "channel_id")), &query)?;
            let apps = items(&found["applications"]);
            let commands: Vec<Value> = items(&found["application_commands"])
                .iter()
                .map(|command| {
                    let app = apps.iter().find(|app| app["id"] == command["application_id"]).map(|app| app["name"].clone());
                    tidy(json!({
                        "name": format!("/{}", command["name"].as_str().unwrap_or_default()),
                        "description": command["description"],
                        "app": app,
                        "options": each(&command["options"], |option| option["name"].clone()),
                    }))
                })
                .collect();
            Ok(json!({ "commands": commands }))
        },
    );
}
