//! MessageNotifier: Equicord's plugin of the same name for Phoenix. Shows a
//! notification when one of the users you list sends a message anywhere
//! you can see it.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Host, LogLevel, NAMED_CHANNEL, NAMED_GUILD, PcStr, Plugin, Status, event_bit,
    export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{Named, ids, user_name};
use serde_json::Value;
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Notify for", ""),
    Opt::text("users", "Users", "User IDs, separated by commas", ""),
];

/// Discord's message types a person writes: a message and a reply.
const WRITTEN: [u64; 2] = [0, 19];

/// Where a message was sent, as the notification says it.
fn place(channel: Option<&Named>, guild: Option<&Named>) -> String {
    match (channel, guild) {
        (Some(channel), Some(guild)) if !channel.name.is_empty() => format!("In {} #{}", guild.name, channel.name),
        (_, Some(guild)) => format!("In {}", guild.name),
        (Some(channel), None) if channel.kind == 3 && !channel.name.is_empty() => format!("In {}", channel.name),
        (Some(channel), None) if channel.kind == 3 => "In a group DM".to_owned(),
        _ => "In your DMs".to_owned(),
    }
}

/// Whether a message is one to notify for: written by a listed user.
fn wanted(message: &Value, users: &std::collections::HashSet<u64>) -> bool {
    let author = message["author"]["id"].as_str().and_then(|id| id.parse::<u64>().ok()).unwrap_or(0);
    WRITTEN.contains(&message["type"].as_u64().unwrap_or(0)) && users.contains(&author)
}

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        if !wanted(&message, &ids(&self.options.text("users"))) {
            return;
        }
        let Ok(events) = self.host.events() else { return };
        let name = user_name(&message["author"]).unwrap_or("Someone").to_owned();
        let channel = events.lookup(NAMED_CHANNEL, event.channel).ok().and_then(|json| Named::parse(&json));
        let guild = (event.guild != 0)
            .then(|| events.lookup(NAMED_GUILD, event.guild).ok().and_then(|json| Named::parse(&json)))
            .flatten();
        let title = format!("{name} sent a message");
        if let Err(status) = events.notify(&title, &place(channel.as_ref(), guild.as_ref()), "", 0) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
    }
}

struct MessageNotifier {
    shared: Arc<Shared>,
}

impl Plugin for MessageNotifier {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("MessageNotifier", "Notifies you when the users you list send a message.")?;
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
    type: MessageNotifier,
    id: "protonncord.message-notifier",
    name: "MessageNotifier",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_users_written_messages_notify() {
        let users = ids("40, 41");
        let message = |author: &str, kind: u64| serde_json::json!({"type": kind, "author": {"id": author, "username": "ann"}});
        assert!(wanted(&message("40", 0), &users));
        assert!(wanted(&message("41", 19), &users));
        assert!(!wanted(&message("42", 0), &users));
        // A pin or a join notice is not written by them.
        assert!(!wanted(&message("40", 6), &users));
    }

    #[test]
    fn the_place_is_named() {
        let named = |name: &str, kind: i64| Named { id: 1, name: name.into(), kind, ..Named::default() };
        assert_eq!(place(Some(&named("general", 0)), Some(&named("Tea Room", 0))), "In Tea Room #general");
        assert_eq!(place(None, Some(&named("Tea Room", 0))), "In Tea Room");
        assert_eq!(place(Some(&named("Club", 3)), None), "In Club");
        assert_eq!(place(Some(&named("", 1)), None), "In your DMs");
        assert_eq!(place(None, None), "In your DMs");
    }
}
