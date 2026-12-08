//! Conversations and reading them.

use super::{Tools, dm_channel, done, emoji_path, files, given, id_number, many_messages, messages_page, number, oldest_first, on, one_message, s, texts, unique};
use crate::{
    json::{items, merged, tidy},
    schema::{channel, choice, choice_or, count, count_or, described, flag, id, list, message, server, short, text, user},
    shape, time,
};
use serde_json::{Value, json};

/// The order of conversations: by their newest message, or by when they
/// were made if they have none.
fn latest(channel: &Value) -> u64 {
    id_number(if channel["last_message_id"].is_null() { &channel["id"] } else { &channel["last_message_id"] })
}

pub(super) fn add(tools: &mut Tools) {
    tools.add(
        "discord_get_channel",
        "One channel, thread, DM or group DM: its name, kind, topic, who is in it, when it last had a message.",
        json!({ "channel_id": channel() }),
        &["channel_id"],
        |context, args| Ok(shape::channel(&context.get(&format!("/channels/{}", s(args, "channel_id")), &[])?)),
    );

    tools.add(
        "discord_list_dms",
        "The account's DMs and group DMs, most recently active first.",
        json!({ "limit": count_or("How many", 1, 500, 100) }),
        &[],
        |context, args| {
            let mut all = items(&context.get("/users/@me/channels", &[])?).to_vec();
            all.sort_by_key(|channel| std::cmp::Reverse(latest(channel)));
            let shown: Vec<Value> = all.iter().take(number(args, "limit").unwrap_or(100) as usize).map(shape::channel).collect();
            Ok(json!({ "conversations": shown, "of": all.len() }))
        },
    );

    tools.add(
        "discord_open_dm",
        "Get the DM with a user, opening one if there is none yet. Sends nothing. Needs Friends and DMs.",
        json!({ "user_id": user() }),
        &["user_id"],
        |context, args| Ok(shape::channel(&dm_channel(context, s(args, "user_id"))?)),
    );

    tools.add(
        "discord_create_group_dm",
        "Start a group DM with friends. Needs Friends and DMs.",
        json!({ "user_ids": list(user(), "The friends to add, 2 to 9", 9), "name": short("A name for the group", 100) }),
        &["user_ids"],
        |context, args| {
            let mut group = context.discord("POST", "/users/@me/channels", &[], Some(json!({ "recipients": args["user_ids"] })))?;
            if let Some(name) = given(args, "name") {
                let id = group["id"].as_str().unwrap_or_default().to_owned();
                context.discord("PATCH", &format!("/channels/{id}"), &[], Some(json!({ "name": name })))?;
                group["name"] = json!(name);
            }
            Ok(shape::channel(&group))
        },
    );

    tools.add(
        "discord_edit_group_dm",
        "Rename a group DM, add a friend to it or remove someone from it. Needs Friends and DMs.",
        json!({
            "channel_id": channel(),
            "name": short("A new name", 100),
            "add_user_id": described(user(), "A friend to add"),
            "remove_user_id": described(user(), "Someone to remove"),
        }),
        &["channel_id"],
        |context, args| {
            let group = format!("/channels/{}", s(args, "channel_id"));
            if !args["name"].is_null() {
                context.discord("PATCH", &group, &[], Some(json!({ "name": args["name"] })))?;
            }
            if let Some(user) = given(args, "add_user_id") {
                context.discord("PUT", &format!("{group}/recipients/{user}"), &[], None)?;
            }
            if let Some(user) = given(args, "remove_user_id") {
                context.discord("DELETE", &format!("{group}/recipients/{user}"), &[], None)?;
            }
            Ok(shape::channel(&context.get(&group, &[])?))
        },
    );

    tools.add(
        "discord_close_dm",
        "Close a DM (its messages stay), or leave a group DM. Needs Friends and DMs.",
        json!({ "channel_id": channel(), "silent": flag("Leave a group without the notice that you left") }),
        &["channel_id"],
        |context, args| {
            context.discord("DELETE", &format!("/channels/{}", s(args, "channel_id")), &[("silent", json!(on(args, "silent")))], None)?;
            Ok(done(json!({})))
        },
    );

    tools.add("discord_get_open_channel", "The channel the user has open in Discord right now.", json!({}), &[], |context, _| {
        let open = context.bridge("open_channel", json!({}))?;
        let Some(channel) = open["channel"].as_str().filter(|channel| !channel.is_empty()) else {
            return Ok(json!({ "open": null, "note": "Discord has not opened a channel in this session yet." }));
        };
        // A channel that cannot be read is still the one that is open.
        let shaped = context.get(&format!("/channels/{channel}"), &[]).map_or_else(|_| json!({ "id": channel }), |found| shape::channel(&found));
        Ok(json!({ "open": shaped }))
    });

    tools.add(
        "discord_show_message",
        "Scroll Discord's window to a message in the channel the user has open and mark it. It cannot switch the window to another channel.",
        json!({ "channel_id": channel(), "message_id": message() }),
        &["channel_id", "message_id"],
        |context, args| {
            context.bridge("show_message", json!({ "channel": args["channel_id"], "message": args["message_id"] }))?;
            Ok(done(json!({ "note": "Discord follows only if that channel is the one open." })))
        },
    );

    tools.add(
        "discord_get_voice_channel",
        "Who is in a voice channel now, as far as Discord has told this client.",
        json!({ "channel_id": channel() }),
        &["channel_id"],
        |context, args| {
            let known = context.bridge("known", json!({ "what": "channels", "id": args["channel_id"] }))?;
            let in_voice = if known["voice"].is_array() { known["voice"].clone() } else { json!([]) };
            // An empty channel is said to be empty, not left out.
            Ok(merged(tidy(json!({ "id": known["id"], "name": known["name"] })), json!({ "in_voice": in_voice })))
        },
    );

    // --- reading

    tools.add(
        "discord_read_messages",
        "Read a channel's messages, oldest first: the newest ones, or the ones before, after or around a message.",
        json!({
            "channel_id": channel(),
            "limit": count_or("How many", 1, 100, 50),
            "before": described(message(), "Only messages older than this one"),
            "after": described(message(), "Only messages newer than this one"),
            "around": described(message(), "The messages around this one"),
        }),
        &["channel_id"],
        |context, args| {
            let query = [
                ("limit", json!(number(args, "limit").unwrap_or(50))),
                ("before", args["before"].clone()),
                ("after", args["after"].clone()),
                ("around", args["around"].clone()),
            ];
            Ok(json!({ "messages": oldest_first(&messages_page(context, s(args, "channel_id"), &query)?) }))
        },
    );

    tools.add(
        "discord_bulk_read_messages",
        "Read many messages at once, oldest first: up to 1000 of one channel, or the newest of several channels.",
        json!({
            "channel_id": channel(),
            "channel_ids": list(channel(), "Several channels to read the newest of", 25),
            "limit": count_or("How many per channel", 1, 1000, 200),
            "before": described(message(), "Only messages older than this one"),
            "after": described(message(), "Only messages newer than this one"),
            "after_date": text("Only messages since this date, as 2025-01-31"),
            "before_date": text("Only messages before this date"),
        }),
        &[],
        |context, args| {
            let mut channels: Vec<String> = given(args, "channel_id").map(str::to_owned).into_iter().collect();
            channels.extend(texts(args, "channel_ids"));
            let channels = unique(channels);
            if channels.is_empty() {
                return Err("Give channel_id or channel_ids.".to_owned());
            }
            let bound = |date: &str, message: &str| match given(args, date) {
                Some(date) => time::snowflake_at(date).map(Some),
                None => Ok(given(args, message).map(str::to_owned)),
            };
            let (before, after) = (bound("before_date", "before")?, bound("after_date", "after")?);
            let limit = number(args, "limit").unwrap_or(200).min(if channels.len() > 1 { 200 } else { 1000 }) as usize;
            let read: Vec<Value> = channels
                .iter()
                .map(|channel| match many_messages(context, channel, limit, before.clone(), after.clone()) {
                    Ok(messages) => json!({ "channel_id": channel, "count": messages.len(), "messages": oldest_first(&messages) }),
                    // One channel that cannot be read does not lose the others.
                    Err(error) => json!({ "channel_id": channel, "error": error }),
                })
                .collect();
            if read.len() == 1 && args["channel_ids"].is_null() {
                return Ok(read.into_iter().next().unwrap_or_default());
            }
            Ok(json!({ "channels": read }))
        },
    );

    tools.add(
        "discord_get_message",
        "One message in full, by its channel and its ID.",
        json!({ "channel_id": channel(), "message_id": message() }),
        &["channel_id", "message_id"],
        |context, args| Ok(shape::message(&one_message(context, s(args, "channel_id"), s(args, "message_id"))?)),
    );

    tools.add(
        "discord_get_message_context",
        "A message with the messages around it, oldest first.",
        json!({ "channel_id": channel(), "message_id": message(), "limit": count_or("How many in all", 3, 100, 25) }),
        &["channel_id", "message_id"],
        |context, args| {
            let query = [("limit", json!(number(args, "limit").unwrap_or(25))), ("around", args["message_id"].clone())];
            Ok(json!({ "messages": oldest_first(&messages_page(context, s(args, "channel_id"), &query)?) }))
        },
    );

    tools.add(
        "discord_search_messages",
        "Search messages as Discord's search does: in a whole server, in some of its channels, or in one DM or group DM. Every filter is optional and they combine.",
        json!({
            "server_id": server(),
            "channel_id": described(channel(), "A DM or group DM to search, or one server channel"),
            "channel_ids": list(channel(), "Only these channels of the server", 25),
            "content": short("Words to look for", 1024),
            "author_ids": list(user(), "Only messages by these users", 25),
            "mentions_user_ids": list(user(), "Only messages that mention these users", 25),
            "has": list(choice(&["link", "embed", "file", "image", "video", "sound", "sticker", "poll", "snapshot"]), "Only messages with all of these", 9),
            "pinned": flag("Only pinned messages"),
            "after_date": text("Only messages since this date, as 2025-01-31"),
            "before_date": text("Only messages before this date"),
            "after_message_id": described(message(), "Only messages newer than this one"),
            "before_message_id": described(message(), "Only messages older than this one"),
            "sort_by": choice_or(&["timestamp", "relevance"], "timestamp"),
            "sort_order": choice_or(&["desc", "asc"], "desc"),
            "limit": count_or("How many", 1, 25, 25),
            "offset": count("Skip this many, for the next page", 0, 9975),
        }),
        &[],
        super::search,
    );

    tools.add("discord_list_pins", "A channel's pinned messages.", json!({ "channel_id": channel() }), &["channel_id"], |context, args| {
        let channel = s(args, "channel_id");
        // Discord has two ways to ask; the newer one pages.
        let (status, body) = context.raw("GET", &format!("/channels/{channel}/pins"), &[], None)?;
        if status < 400 && body.is_array() {
            return Ok(json!({ "pins": items(&body).iter().map(shape::message).collect::<Vec<_>>() }));
        }
        let pins = context.get(&format!("/channels/{channel}/messages/pins"), &[("limit", json!(50))])?;
        let shaped: Vec<Value> =
            items(&pins["items"]).iter().map(|item| merged(shape::message(&item["message"]), json!({ "pinned_at": item["pinned_at"] }))).collect();
        Ok(json!({ "pins": shaped, "more": pins["has_more"] == true }))
    });

    tools.add(
        "discord_list_reactions",
        "Who reacted to a message with an emoji.",
        json!({
            "channel_id": channel(),
            "message_id": message(),
            "emoji": text("An emoji: the character itself, or name:id for a server's own"),
            "limit": count_or("How many", 1, 100, 50),
            "after": described(user(), "Only users after this one, for the next page"),
        }),
        &["channel_id", "message_id", "emoji"],
        |context, args| {
            let path = format!("/channels/{}/messages/{}/reactions/{}", s(args, "channel_id"), s(args, "message_id"), emoji_path(s(args, "emoji")));
            let users = context.get(&path, &[("limit", json!(number(args, "limit").unwrap_or(50))), ("after", args["after"].clone())])?;
            Ok(json!({ "users": items(&users).iter().map(shape::user).collect::<Vec<_>>() }))
        },
    );

    tools.add(
        "discord_download_attachment",
        "Download a message's attachment to this computer and return its path. An image or a sound up to 5 MiB is also returned to look at or listen to.",
        json!({
            "channel_id": channel(),
            "message_id": message(),
            "attachment_id": id("Which attachment, by ID"),
            "index": count_or("Which attachment, counted from 0", 0, 20, 0),
            "url": text("Or the attachment's link from a message just read"),
            "filename": text("A name to save it under"),
        }),
        &[],
        |context, args| {
            let file = files::resolve_attachment(context, args)?;
            let name = given(args, "filename").or(file.filename.as_deref());
            Ok(tidy(json!({ "attachment": file.attachment, "download": files::download(context, &file.url, name)? })))
        },
    );
}
