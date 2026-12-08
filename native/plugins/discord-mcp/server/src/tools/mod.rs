//! The tools: what each is called, what it takes and what it does. Each
//! asks the plugin, which asks Discord if the user's switches allow it.

mod account;
mod bar;
mod conversations;
mod events;
mod files;
mod manage;
mod people;
mod servers;
mod writing;

use crate::{
    bridge::Context,
    json::{self, merged},
    schema, shape, time,
};
use serde_json::{Value, json};
use std::sync::LazyLock;

/// What a tool does with its checked arguments.
pub type Run = fn(&Context, &Value) -> Result<Value, String>;

pub struct Tool {
    pub name: &'static str,
    pub description: String,
    /// Its arguments, as a JSON Schema.
    pub schema: Value,
    pub run: Run,
}

/// The tools, as they are gathered.
struct Tools(Vec<Tool>);

impl Tools {
    fn add(&mut self, name: &'static str, description: &str, properties: Value, required: &[&str], run: Run) {
        self.0.push(Tool { name, description: description.to_owned(), schema: schema::object(properties, required), run });
    }
}

static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    let mut tools = Tools(Vec::new());
    account::add(&mut tools);
    servers::add(&mut tools);
    bar::add(&mut tools);
    conversations::add(&mut tools);
    writing::add(&mut tools);
    people::add(&mut tools);
    manage::add(&mut tools);
    events::add(&mut tools);
    tools.0
});

/// Every tool, in the order an AI tool is shown them.
pub fn all() -> &'static [Tool] {
    &TOOLS
}

pub fn find(name: &str) -> Option<&'static Tool> {
    all().iter().find(|tool| tool.name == name)
}

/// The text of argument `name`, empty if it was not given.
fn s<'a>(args: &'a Value, name: &str) -> &'a str {
    args[name].as_str().unwrap_or_default()
}

/// The text of argument `name`, if it was given and is not empty.
fn given<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    json::text(&args[name])
}

fn number(args: &Value, name: &str) -> Option<i64> {
    args[name].as_i64()
}

fn on(args: &Value, name: &str) -> bool {
    args[name] == true
}

/// The texts of the list argument `name`.
fn texts(args: &Value, name: &str) -> Vec<String> {
    json::items(&args[name]).iter().filter_map(|item| item.as_str().map(str::to_owned)).collect()
}

/// `items` without what is in it a second time, in order.
fn unique(items: Vec<String>) -> Vec<String> {
    let mut seen = Vec::with_capacity(items.len());
    for item in items {
        if !seen.contains(&item) {
            seen.push(item);
        }
    }
    seen
}

/// What a tool that only does something answers.
fn done(what: Value) -> Value {
    merged(json!({ "done": true }), what)
}

/// A tool's arguments: `more` beside those in `base`.
fn with(base: Value, more: Value) -> Value {
    merged(base, more)
}

fn id_number(id: &Value) -> u64 {
    id.as_str().and_then(|id| id.parse().ok()).unwrap_or(0)
}

/// An invite's code out of the code or its link.
fn invite_code(given: &str) -> String {
    json::path_part(given.trim().trim_end_matches('/').rsplit('/').next().unwrap_or_default())
}

/// An emoji as a path takes it: the character, or `name:id` of a custom
/// one, however it was written (`<:name:id>`, `<a:name:id>`, `:name:id`).
pub fn emoji_path(emoji: &str) -> String {
    let written = emoji.trim();
    let inner = written.strip_prefix('<').unwrap_or(written);
    let inner = inner.strip_suffix('>').unwrap_or(inner);
    let custom = inner.rsplit_once(':').and_then(|(name, id)| {
        let name = name.strip_prefix("a:").or_else(|| name.strip_prefix(':')).unwrap_or(name);
        let named = !name.is_empty() && name.chars().all(|letter| letter.is_alphanumeric() || matches!(letter, '_' | '~'));
        let numbered = (15..=20).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit());
        (named && numbered).then(|| format!("{name}:{id}"))
    });
    json::path_part(custom.as_deref().unwrap_or(written))
}

/// One page of a channel's messages, newest first, as Discord pages them.
fn messages_page(context: &Context, channel: &str, query: &[(&str, Value)]) -> Result<Vec<Value>, String> {
    match context.get(&format!("/channels/{channel}/messages"), query)? {
        Value::Array(page) => Ok(page),
        _ => Ok(Vec::new()),
    }
}

/// Up to `limit` messages, newest first, between `after` and `before`
/// where they are given.
fn many_messages(context: &Context, channel: &str, limit: usize, mut before: Option<String>, mut after: Option<String>) -> Result<Vec<Value>, String> {
    let mut found: Vec<Value> = Vec::new();
    while found.len() < limit {
        // Discord takes one of the two: between both, it is paged forward
        // from `after` and stopped at `before`.
        let size = json!((limit - found.len()).min(100));
        let page = match &after {
            Some(after) => messages_page(context, channel, &[("limit", size), ("after", json!(after))])?,
            None => messages_page(context, channel, &[("limit", size), ("before", json!(before))])?,
        };
        let Some(newest) = page.first().map(|message| message["id"].clone()) else { break };
        let whole = page.len();
        if after.is_some() {
            // The oldest page comes first, each page newest first.
            let stop = before.as_ref().and_then(|before| before.parse::<u64>().ok());
            let inside: Vec<Value> = page.into_iter().filter(|message| stop.is_none_or(|stop| id_number(&message["id"]) < stop)).collect();
            let all = inside.len() == whole;
            found.splice(0..0, inside);
            if !all {
                break;
            }
            after = newest.as_str().map(str::to_owned);
        } else {
            before = page.last().and_then(|message| message["id"].as_str().map(str::to_owned));
            found.extend(page);
        }
        if whole < 100 {
            break;
        }
    }
    Ok(found)
}

/// Messages as read: shaped, the oldest first.
fn oldest_first(messages: &[Value]) -> Value {
    Value::Array(messages.iter().rev().map(shape::message).collect())
}

fn one_message(context: &Context, channel: &str, message: &str) -> Result<Value, String> {
    let page = messages_page(context, channel, &[("limit", json!(1)), ("around", json!(message))])?;
    page.into_iter()
        .find(|found| found["id"] == message)
        .ok_or_else(|| format!("There is no message {message} in channel {channel}, or the account cannot read it."))
}

/// The DM with `user`, opened if there was none.
fn dm_channel(context: &Context, user: &str) -> Result<Value, String> {
    context.discord("POST", "/users/@me/channels", &[], Some(json!({ "recipients": [user] })))
}

/// Sends what the arguments of a sending tool say to `channel`.
fn send_message(context: &Context, channel: &str, args: &Value) -> Result<Value, String> {
    let files = texts(args, "files");
    let stickers = texts(args, "sticker_ids");
    if s(args, "content").is_empty() && files.is_empty() && stickers.is_empty() {
        return Err("A message needs content, files or a sticker.".to_owned());
    }
    let mut body = json!({
        "content": s(args, "content"),
        "nonce": time::nonce(),
        "tts": on(args, "tts"),
        "flags": if on(args, "silent") { 4096 } else { 0 },
    });
    if let Some(reply) = given(args, "reply_to_message_id") {
        body["message_reference"] = json!({ "message_id": reply, "channel_id": channel, "fail_if_not_exists": false });
        body["allowed_mentions"] = json!({ "parse": ["users", "roles", "everyone"], "replied_user": on(args, "mention_replied_user") });
    }
    if !stickers.is_empty() {
        body["sticker_ids"] = json!(stickers);
    }
    if !files.is_empty() {
        body["attachments"] = files::upload(context, channel, &files, on(args, "spoiler_files"))?;
    }
    Ok(shape::message(&context.discord("POST", &format!("/channels/{channel}/messages"), &[], Some(body))?))
}

/// The server `channel` is in; nothing for a DM.
fn server_of(context: &Context, channel: &str) -> Result<Option<String>, String> {
    Ok(context.get(&format!("/channels/{channel}"), &[])?["guild_id"].as_str().map(str::to_owned))
}

/// Searches as `discord_search_messages` is asked to.
fn search(context: &Context, args: &Value) -> Result<Value, String> {
    let bound = |date: &str, message: &str| match given(args, date) {
        Some(date) => time::snowflake_at(date).map(|id| json!(id)),
        None => Ok(args[message].clone()),
    };
    let channel = given(args, "channel_id");
    let mut server = given(args, "server_id").map(str::to_owned);
    let mut values = vec![
        ("content", args["content"].clone()),
        ("author_id", args["author_ids"].clone()),
        ("mentions", args["mentions_user_ids"].clone()),
        ("has", args["has"].clone()),
        ("pinned", args["pinned"].clone()),
        ("min_id", bound("after_date", "after_message_id")?),
        ("max_id", bound("before_date", "before_message_id")?),
        ("sort_by", args["sort_by"].clone()),
        ("sort_order", args["sort_order"].clone()),
        ("offset", args["offset"].clone()),
        ("limit", json!(number(args, "limit").unwrap_or(25))),
        ("include_nsfw", json!(true)),
    ];
    let mut path = None;
    if let (None, Some(channel)) = (&server, channel) {
        server = server_of(context, channel)?;
        if server.is_none() {
            path = Some(format!("/channels/{channel}/messages/search"));
        }
    }
    let path = match path {
        Some(path) => path,
        None => {
            let server = server.ok_or("Give server_id to search a server, or channel_id to search one conversation.")?;
            let mut channels = texts(args, "channel_ids");
            channels.extend(channel.map(str::to_owned));
            values.push(("channel_id", json!(channels)));
            format!("/guilds/{server}/messages/search")
        }
    };
    for attempt in 0.. {
        let (status, body) = context.raw("GET", &path, &values, None)?;
        // Discord is still indexing the place: it says when to ask again.
        if status == 202 && attempt < 3 {
            let wait = (body["retry_after"].as_f64().unwrap_or(2.0) * 1000.0).ceil().clamp(0.0, 8000.0);
            std::thread::sleep(std::time::Duration::from_millis(wait as u64));
            continue;
        }
        if status == 202 {
            return Err("Discord is still indexing this place for search. Try again in a minute.".to_owned());
        }
        if status >= 400 {
            return Err(crate::bridge::refusal(status, &body));
        }
        // Each match comes with the messages around it; the match is marked.
        let messages = json::items(&body["messages"]).iter().map(|group| {
            let around = json::items(group);
            shape::message(around.iter().find(|message| message["hit"] == true).or(around.first()).unwrap_or(&Value::Null))
        });
        let mut found = json!({ "total": body["total_results"], "messages": messages.collect::<Vec<_>>() });
        if body["threads"].is_array() {
            found["threads"] = json::each(&body["threads"], shape::channel);
        }
        return Ok(found);
    }
    unreachable!("the loop returns")
}

/// What `muted` for `minutes` is in Discord's notification settings.
fn mute_settings(muted: bool, minutes: Option<i64>) -> Value {
    match (muted, minutes) {
        (false, _) => json!({ "muted": false, "mute_config": null }),
        (true, None | Some(0)) => json!({ "muted": true, "mute_config": { "selected_time_window": -1, "end_time": null } }),
        (true, Some(minutes)) => json!({
            "muted": true,
            "mute_config": { "selected_time_window": minutes * 60, "end_time": time::iso(time::now() + minutes * 60_000) },
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_described_and_takes_an_object() {
        let tools = all();
        assert_eq!(tools.len(), 100);
        let mut names = Vec::new();
        for tool in tools {
            assert!(tool.name.starts_with("discord_") && tool.name.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_'), "{}", tool.name);
            assert!(!names.contains(&tool.name), "{} twice", tool.name);
            names.push(tool.name);
            assert!(tool.description.len() > 20, "{}", tool.name);
            assert_eq!(tool.schema["type"], "object");
            assert_eq!(tool.schema["additionalProperties"], false);
            let properties = tool.schema["properties"].as_object().unwrap();
            for required in tool.schema["required"].as_array().unwrap() {
                assert!(properties.contains_key(required.as_str().unwrap()), "{} requires {required}", tool.name);
            }
            for (name, property) in properties {
                assert!(property.is_object(), "{}.{name}", tool.name);
                // What the argument check cannot read, it would let through.
                let kind = &property["type"];
                let known = ["string", "integer", "boolean", "array", "object"];
                assert!(
                    kind.as_str().is_some_and(|kind| known.contains(&kind))
                        || kind.as_array().is_some_and(|kinds| kinds.iter().all(|kind| known.contains(&kind.as_str().unwrap()))),
                    "{}.{name}",
                    tool.name
                );
            }
        }
        // The tools the first DiscordMCP had keep their names.
        for old in [
            "discord_connection_status", "discord_list_servers", "discord_list_server_folders", "discord_list_server_activity",
            "discord_create_server_folder", "discord_rename_server_folder", "discord_delete_server_folder", "discord_move_servers",
            "discord_reorder_server_folder", "discord_list_server_channels", "discord_list_dms", "discord_read_messages",
            "discord_bulk_read_messages", "discord_search_messages", "discord_get_message", "discord_download_attachment",
            "discord_send_message", "discord_delete_own_message", "discord_subscribe_channel", "discord_wait_for_message",
            "discord_list_subscriptions", "discord_unsubscribe_channel",
        ] {
            assert!(names.contains(&old), "{old}");
        }
    }

    #[test]
    fn emojis_and_invites_are_written_as_discord_takes_them() {
        assert_eq!(emoji_path("\u{1F44D}"), "%F0%9F%91%8D");
        assert_eq!(emoji_path("<:party:123456789012345678>"), "party%3A123456789012345678");
        assert_eq!(emoji_path("<a:spin:123456789012345678>"), "spin%3A123456789012345678");
        assert_eq!(emoji_path("party:123456789012345678"), "party%3A123456789012345678");
        assert_eq!(emoji_path(":party:123456789012345678"), "party%3A123456789012345678");
        // A name that starts with an a keeps it.
        assert_eq!(emoji_path("abc:123456789012345678"), "abc%3A123456789012345678");
        assert_eq!(emoji_path(" \u{2764}\u{FE0F} "), "%E2%9D%A4%EF%B8%8F");
        assert_eq!(emoji_path("a/b:1"), "a%2Fb%3A1");
        assert_eq!(invite_code("https://discord.gg/abc123"), "abc123");
        assert_eq!(invite_code(" abc123 "), "abc123");
        assert_eq!(invite_code("https://discord.com/invite/abc-123/"), "abc-123");
        assert_eq!(invite_code("a b?c"), "a%20b%3Fc");
    }

    #[test]
    fn a_mute_is_for_a_time_or_until_unmuted() {
        assert_eq!(mute_settings(false, Some(5)), json!({"muted": false, "mute_config": null}));
        assert_eq!(mute_settings(true, None)["mute_config"]["selected_time_window"], -1);
        let timed = mute_settings(true, Some(30));
        assert_eq!(timed["mute_config"]["selected_time_window"], 1800);
        assert!(time::parse_date(timed["mute_config"]["end_time"].as_str().unwrap()).unwrap() > time::now());
    }
}
