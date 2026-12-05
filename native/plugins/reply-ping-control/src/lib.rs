//! ReplyPingControl: Equicord's plugin of the same name for Phoenix. A reply
//! to one of your messages that was sent without a ping still shows a
//! notification, from everyone or from the people you list.
//!
//! The original also takes the ping off replies from everyone else. That
//! needs Phoenix's mention state, which no interface gives plugins, so this
//! port only adds notifications.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Events, Host, LogLevel, PcStr, Plugin, Status, event_bit, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{one_line, snowflake, user_name};
use serde_json::Value;
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "ReplyPingControl";
const DESCRIPTION: &str = "Notifies you of replies to your messages that were sent without a ping.";
const OPTIONS: &[Opt] = &[
    Opt::section("Replies to you", "Replies that ping you notify as before"),
    Opt::switch("always", "Every reply", "Notify for replies from everyone", true),
    Opt::text("users", "Always from", "User IDs, separated by commas, notified when Every reply is off", ""),
    Opt::switch("sound", "Sound", "With each notification", true),
];
const SOUND: &str = "Windows Notify Messaging.wav";

/// What a message is to the account.
#[derive(Debug, PartialEq, Eq)]
enum Reply {
    /// Not a reply to one of the account's messages.
    Other,
    /// A reply to the account that already pings it.
    Pinged,
    /// A reply the account sent to itself.
    Own,
    /// A reply from someone else, sent without a ping.
    Unpinged { author: u64 },
}

fn reply(message: &Value, account: u64) -> Reply {
    if account == 0 || snowflake(&message["referenced_message"]["author"]["id"]) != account {
        return Reply::Other;
    }
    let author = snowflake(&message["author"]["id"]);
    if author == account {
        return Reply::Own;
    }
    let mentioned = message["mentions"]
        .as_array()
        .is_some_and(|mentions| mentions.iter().any(|user| snowflake(&user["id"]) == account));
    if mentioned || message["mention_everyone"] == Value::Bool(true) {
        return Reply::Pinged;
    }
    Reply::Unpinged { author }
}

/// The user IDs in a comma-separated list.
fn users(list: &str) -> Vec<u64> {
    list.split([',', ' ', '\n']).filter_map(|id| id.trim().parse().ok()).collect()
}

struct Shared {
    host: Host,
    events: Events,
    options: Options,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        let Ok(message) = serde_json::from_str::<Value>(event.json) else { return };
        match reply(&message, event.account) {
            Reply::Other | Reply::Pinged => {}
            Reply::Own => self.host.log(LogLevel::INFO, "a reply to one of your messages, from you"),
            Reply::Unpinged { author } => {
                if !self.options.on("always") && !users(&self.options.text("users")).contains(&author) {
                    return;
                }
                let name = user_name(&message["author"]).unwrap_or("Someone");
                let volume = if self.options.on("sound") { 100 } else { 0 };
                match self.events.notify(&format!("{name} replied to you"), &one_line(event.text, 200), SOUND, volume) {
                    Ok(()) => self.host.log(LogLevel::INFO, "notified a reply sent without a ping"),
                    Err(status) => self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}")),
                }
            }
        }
    }
}

struct ReplyPingControl {
    shared: Arc<Shared>,
}

impl Plugin for ReplyPingControl {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, events: host.events()?, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared.events.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| events.event(event))?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        let _ = self.shared.events.unsubscribe();
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: ReplyPingControl,
    id: "protonncord.reply-ping-control",
    name: "ReplyPingControl",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(author: &str, to: &str, mentions: &[&str]) -> Value {
        let mentions: Vec<Value> = mentions.iter().map(|id| json!({ "id": id })).collect();
        json!({ "author": { "id": author }, "referenced_message": { "author": { "id": to } }, "mentions": mentions })
    }

    #[test]
    fn replies_are_sorted_by_who_sent_them_and_whether_they_ping() {
        assert_eq!(reply(&message("2", "1", &[]), 1), Reply::Unpinged { author: 2 });
        assert_eq!(reply(&message("2", "1", &["1"]), 1), Reply::Pinged);
        assert_eq!(reply(&message("1", "1", &[]), 1), Reply::Own);
        assert_eq!(reply(&message("2", "3", &[]), 1), Reply::Other);
        assert_eq!(reply(&json!({ "author": { "id": "2" } }), 1), Reply::Other);
        let mut everyone = message("2", "1", &[]);
        everyone["mention_everyone"] = Value::Bool(true);
        assert_eq!(reply(&everyone, 1), Reply::Pinged);
    }

    #[test]
    fn the_list_reads_ids() {
        assert_eq!(users("12, 34,x\n56"), vec![12, 34, 56]);
        assert!(users("").is_empty());
    }
}
