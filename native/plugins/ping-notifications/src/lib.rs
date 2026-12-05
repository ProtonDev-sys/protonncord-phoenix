//! PingNotifications: Equicord's plugin of the same name for Phoenix.
//! Shows a notification for mentions of you, for direct messages and, if
//! you want, for anything your friends send in servers, with mentions
//! written out as names.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Events, Host, LogLevel, NAMED_CHANNEL, NAMED_USER, PcStr, Plugin, Status, event_bit,
    export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{Named, one_line, snowflake, user_name};
use serde_json::Value;
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Notify for", ""),
    Opt::switch("mentions", "Mentions of you", "", true),
    Opt::switch("dms", "Direct messages", "And group DMs", true),
    Opt::switch("friends", "Friends in servers", "Anything they send", false),
    Opt::section("Leave out", ""),
    Opt::switch("blocked", "Blocked users", "", true),
];

/// The longest body shown.
const LONGEST: usize = 200;

/// Why a message is notified.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reason {
    Mention,
    Direct,
    Friend,
}

/// Which rule a message meets, given the options, whether it is in a
/// private conversation, and whether its author is a friend.
fn reason(message: &Value, account: u64, private: bool, friend: bool, on: impl Fn(&str) -> bool) -> Option<Reason> {
    let mentioned = message["mentions"].as_array().into_iter().flatten().any(|user| snowflake(&user["id"]) == account);
    if on("mentions") && mentioned {
        Some(Reason::Mention)
    } else if on("friends") && friend && !private {
        Some(Reason::Friend)
    } else if on("dms") && private {
        Some(Reason::Direct)
    } else {
        None
    }
}

/// The text with mentions written as `@name`, on one line.
fn body(message: &Value) -> String {
    let mut text = message["content"].as_str().unwrap_or_default().to_owned();
    for user in message["mentions"].as_array().into_iter().flatten() {
        let (id, name) = (snowflake(&user["id"]), user["username"].as_str().unwrap_or_default());
        for written in [format!("<@{id}>"), format!("<@!{id}>")] {
            text = text.replace(&written, &format!("@{name}"));
        }
    }
    if text.trim().is_empty() { "(an attachment or embed)".to_owned() } else { one_line(&text, LONGEST) }
}

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        let Ok(events) = self.host.events() else { return };
        let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        let private = event.guild == 0;
        let on = |id: &str| self.options.on(id);
        if event.user == event.account {
            // The account's own messages never notify; saying so shows the
            // rules ran.
            if reason(&message, event.account, private, false, on).is_some() {
                self.host.log(LogLevel::INFO, "your own message is never notified");
            }
            return;
        }
        let author = relationship(&events, event.user);
        if on("blocked") && author == 2 {
            return;
        }
        let Some(_) = reason(&message, event.account, private, author == 1, on) else { return };
        let name = user_name(&message["author"]).unwrap_or("Someone");
        let channel = events.lookup(NAMED_CHANNEL, event.channel).ok().and_then(|json| Named::parse(&json));
        let place = match channel {
            Some(channel) if !private && !channel.name.is_empty() => format!("#{}", channel.name),
            Some(channel) if channel.kind == 3 && !channel.name.is_empty() => channel.name,
            Some(channel) if channel.kind == 3 => "a group DM".to_owned(),
            _ if private => "your DMs".to_owned(),
            _ => "a server".to_owned(),
        };
        if let Err(status) = events.notify(&format!("{name} in {place}"), &body(&message), "", 0) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
    }
}

/// The account's relationship with a user: 1 friend, 2 blocked, 0 none.
fn relationship(events: &Events, user: u64) -> i64 {
    events.lookup(NAMED_USER, user).ok().and_then(|json| Named::parse(&json)).map_or(0, |user| user.kind)
}

struct PingNotifications {
    shared: Arc<Shared>,
}

impl Plugin for PingNotifications {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("PingNotifications", "Notifies you of mentions, direct messages and friends.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| events.event(event))
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
        }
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
    type: PingNotifications,
    id: "protonncord.ping-notifications",
    name: "PingNotifications",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_rules_pick_mentions_dms_and_friends() {
        let defaults = |id: &str| matches!(id, "mentions" | "dms" | "blocked");
        let all = |_: &str| true;
        let mention = json!({"mentions": [{"id": "7", "username": "me"}]});
        let plain = json!({"mentions": []});
        assert_eq!(reason(&mention, 7, false, false, defaults), Some(Reason::Mention));
        assert_eq!(reason(&plain, 7, true, false, defaults), Some(Reason::Direct));
        assert_eq!(reason(&plain, 7, false, true, defaults), None);
        assert_eq!(reason(&plain, 7, false, true, all), Some(Reason::Friend));
        // A friend in a DM is a direct message.
        assert_eq!(reason(&plain, 7, true, true, all), Some(Reason::Direct));
        assert_eq!(reason(&mention, 8, false, false, defaults), None);
    }

    #[test]
    fn mentions_are_written_as_names() {
        let message = json!({"content": "hi <@7> and <@!8>\nbye", "mentions": [{"id": "7", "username": "me"}, {"id": "8", "username": "bo"}]});
        assert_eq!(body(&message), "hi @me and @bo bye");
        assert_eq!(body(&json!({"content": ""})), "(an attachment or embed)");
        assert_eq!(body(&json!({"content": "x".repeat(300)})).chars().count(), LONGEST + 1);
    }
}
