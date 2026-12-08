//! What happens, as it happens: subscriptions to Discord's events, and
//! the two tools that fit nowhere else.

use super::{Tools, given, number, on, s};
use crate::{
    bridge::Context,
    json::{items, merged, nonzero, tidy},
    schema::{channel, choice, choice_or, count_or, flag, list, server, short, text, user},
    shape,
};
use serde_json::{Value, json};
use std::time::Duration;

/// The kinds of event a subscription can collect.
const EVENTS: [&str; 14] = [
    "message_create",
    "message_update",
    "message_delete",
    "typing_start",
    "presence_update",
    "relationship_add",
    "relationship_remove",
    "guild_remove",
    "channel_recipient_add",
    "channel_recipient_remove",
    "channel_delete",
    "voice_state",
    "call_create",
    "read_state",
];

/// How much longer than the wait itself the plugin has to answer it.
const ANSWER_MARGIN: Duration = Duration::from_secs(15);

fn subscription() -> Value {
    text("A subscription's ID")
}

/// Waits until `subscription` has events, at most `seconds`.
fn wait_for(context: &Context, subscription: &str, seconds: Option<i64>, limit: Option<i64>) -> Result<Value, String> {
    let timeout = seconds.unwrap_or(60).clamp(1, 300) as u64 * 1000;
    let asked = json!({ "subscription": subscription, "timeout_ms": timeout, "limit": limit.unwrap_or(50) });
    let found = context.bridge_within("wait", asked, Duration::from_millis(timeout) + ANSWER_MARGIN)?;
    let events: Vec<Value> = items(&found["events"]).iter().map(shape::event).collect();
    let more = tidy(json!({ "missed": nonzero(&found["dropped"]), "more_waiting": nonzero(&found["more"]) }));
    Ok(merged(json!({ "timed_out": found["timed_out"] == true, "events": events }), more))
}

fn unsubscribe(context: &Context, args: &Value) -> Result<Value, String> {
    context.bridge("unsubscribe", json!({ "subscription": args["subscription_id"] }))
}

pub(super) fn add(tools: &mut Tools) {
    tools.add(
        "discord_subscribe_events",
        "Start collecting events as Discord sends them: new, edited and deleted messages, typing, presence, voice, friends and more, everywhere or only in some channels, servers or from some users. Returns a subscription to wait on with discord_wait_for_events. What the account does itself is left out unless include_own. A subscription nobody waits on for 15 minutes ends.",
        json!({
            "events": list(choice(&EVENTS), "The kinds of event", EVENTS.len() as u64),
            "channel_ids": list(channel(), "Only in these channels", 100),
            "server_ids": list(server(), "Only in these servers", 100),
            "user_ids": list(user(), "Only from these users", 100),
            "include_own": flag("Also what the account itself does"),
        }),
        &["events"],
        |context, args| {
            let asked = tidy(json!({
                "events": args["events"],
                "channels": args["channel_ids"],
                "servers": args["server_ids"],
                "users": args["user_ids"],
            }));
            context.bridge("subscribe", merged(asked, json!({ "include_own": on(args, "include_own") })))
        },
    );

    tools.add(
        "discord_subscribe_channel",
        "Start collecting the new messages of one channel. Returns a subscription to wait on with discord_wait_for_message.",
        json!({ "channel_id": channel(), "include_own": flag("Also the account's own messages") }),
        &["channel_id"],
        |context, args| {
            let asked = json!({ "events": ["message_create"], "channels": [args["channel_id"]], "include_own": on(args, "include_own") });
            context.bridge("subscribe", asked)
        },
    );

    tools.add(
        "discord_wait_for_events",
        "Wait until a subscription has events, at most timeout_seconds, and return them, oldest first. Events that came between waits are kept, up to 500.",
        json!({ "subscription_id": subscription(), "timeout_seconds": count_or("How long to wait", 1, 300, 60), "limit": count_or("How many at once", 1, 500, 50) }),
        &["subscription_id"],
        |context, args| wait_for(context, s(args, "subscription_id"), number(args, "timeout_seconds"), number(args, "limit")),
    );

    tools.add(
        "discord_wait_for_message",
        "Wait for the next new messages of a subscription, at most timeout_seconds. With channel_id and no subscription it listens only while it waits, so messages between two calls are missed: subscribe first to miss none.",
        json!({ "subscription_id": subscription(), "channel_id": channel(), "timeout_seconds": count_or("How long to wait", 1, 300, 60) }),
        &[],
        |context, args| {
            let seconds = number(args, "timeout_seconds");
            if let Some(subscription) = given(args, "subscription_id") {
                return wait_for(context, subscription, seconds, None);
            }
            let Some(channel) = given(args, "channel_id") else {
                return Err("Give subscription_id or channel_id.".to_owned());
            };
            let made = context.bridge("subscribe", json!({ "events": ["message_create"], "channels": [channel] }))?;
            let subscription = made["subscription"].as_str().ok_or("DiscordMCP did not start listening.")?;
            let found = wait_for(context, subscription, seconds, None);
            // It listened only for this wait, whatever came of it.
            let _ = context.bridge("unsubscribe", json!({ "subscription": subscription }));
            found
        },
    );

    tools.add("discord_list_subscriptions", "The subscriptions open now, and how many events each holds.", json!({}), &[], |context, _| {
        Ok(json!({ "subscriptions": context.bridge("subscriptions", json!({}))? }))
    });

    tools.add(
        "discord_unsubscribe",
        "End a subscription; the events it still held are dropped.",
        json!({ "subscription_id": subscription() }),
        &["subscription_id"],
        unsubscribe,
    );

    tools.add(
        "discord_unsubscribe_channel",
        "End a subscription made with discord_subscribe_channel.",
        json!({ "subscription_id": subscription() }),
        &["subscription_id"],
        unsubscribe,
    );

    // --- the rest

    tools.add(
        "discord_notify",
        "Show the user a desktop notification from Discord.",
        json!({ "title": short("Its title", 120), "body": short("Its text", 400) }),
        &["title"],
        |context, args| context.bridge("notify", json!({ "title": args["title"], "body": s(args, "body") })),
    );

    tools.add(
        "discord_api_request",
        "Any other request to Discord's API (v9) as the user, for what no tool here covers. The path starts after /api/v9, as /guilds/123/roles. The same switches apply, by what the request does; requests that sign in, change the account's security or spend money are never made. Returns Discord's status and answer as they are.",
        json!({
            "method": choice_or(&["GET", "POST", "PUT", "PATCH", "DELETE"], "GET"),
            "path": short("The path, as /users/@me/guilds", 1800),
            "query": { "type": "object", "description": "Query parameters", "additionalProperties": true },
            "body": { "type": ["object", "array"], "description": "A JSON object or array to send" },
        }),
        &["path"],
        |context, args| {
            let path = s(args, "path");
            if !path.starts_with('/') {
                return Err("The path starts with /, after /api/v9.".to_owned());
            }
            let query: Vec<(&str, Value)> =
                args["query"].as_object().into_iter().flatten().map(|(name, value)| (name.as_str(), value.clone())).collect();
            let body = Some(args["body"].clone()).filter(|body| !body.is_null());
            let (status, body) = context.raw(given(args, "method").unwrap_or("GET"), path, &query, body)?;
            Ok(json!({ "status": status, "body": body }))
        },
    );
}
