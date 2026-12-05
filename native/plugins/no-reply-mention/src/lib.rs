//! NoReplyMention: Vencord's plugin of the same name for Phoenix. Replies
//! you send do not ping the person you reply to. The change is made to the
//! message as it leaves: Discord's `allowed_mentions.replied_user` is set to
//! false, so mentions written in the text still ping.

use protoncord_phoenix_api::{Host, LogLevel, PcStr, Plugin, Status, export_plugin, options::{Options, Row}};
use protonncord_plugin_kit::{
    edit_body,
    serde_json::{Map, Value, json},
};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "NoReplyMention";
const DESCRIPTION: &str = "Replies you send do not ping the person you reply to.";

/// Whether a message body is a reply.
fn is_reply(body: &str) -> bool {
    protonncord_plugin_kit::serde_json::from_str::<Value>(body)
        .is_ok_and(|body| body.get("message_reference").is_some_and(|reference| reference.get("message_id").is_some()))
}

/// A reply's body with its ping taken off, or `None` when it is not a reply
/// or already does not ping.
fn without_ping(body: &str) -> Option<String> {
    edit_body(body, |fields| {
        if !fields.get("message_reference").is_some_and(|reference| reference.get("message_id").is_some()) {
            return false;
        }
        match fields.get_mut("allowed_mentions") {
            Some(Value::Object(allowed)) => {
                if allowed.get("replied_user") == Some(&Value::Bool(false)) {
                    return false;
                }
                allowed.insert("replied_user".into(), Value::Bool(false));
            }
            // Without `allowed_mentions` Discord pings every mention in the
            // text and the replied user; this keeps the first.
            _ => {
                let allowed: Map<String, Value> =
                    json!({ "parse": ["users", "roles", "everyone"], "replied_user": false }).as_object().cloned().unwrap_or_default();
                fields.insert("allowed_mentions".into(), Value::Object(allowed));
            }
        }
        true
    })
}

struct NoReplyMention {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for NoReplyMention {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, &[])?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        self.options.set_extra(vec![
            Row::Section { title: "Replies".into(), subtitle: String::new() },
            Row::Text { title: "Replies do not ping".into(), subtitle: "Mentions you write in the text still ping".into() },
        ])?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let host = self.host;
        self.host.send_hooks()?.set(move |outgoing| {
            // An edit never pings again.
            if outgoing.message != 0 || !is_reply(outgoing.body) {
                return None;
            }
            let changed = without_ping(outgoing.body);
            host.log(LogLevel::INFO, if changed.is_some() { "took the ping off a reply" } else { "a reply that pings no one already" });
            changed
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<NoReplyMention>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: NoReplyMention,
    id: "protonncord.no-reply-mention",
    name: "NoReplyMention",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(body: &str) -> Value {
        let changed = without_ping(body).expect("changed");
        protonncord_plugin_kit::serde_json::from_str::<Value>(&changed).unwrap()["allowed_mentions"].clone()
    }

    #[test]
    fn replies_lose_their_ping() {
        let reply = r#"{"content":"hi","message_reference":{"message_id":"1","channel_id":"2"},"allowed_mentions":{"parse":["users"],"replied_user":true}}"#;
        assert_eq!(allowed(reply), json!({ "parse": ["users"], "replied_user": false }));
        let bare = r#"{"content":"hi","message_reference":{"message_id":"1"}}"#;
        assert_eq!(allowed(bare), json!({ "parse": ["users", "roles", "everyone"], "replied_user": false }));
    }

    #[test]
    fn other_messages_are_left_alone() {
        assert_eq!(without_ping(r#"{"content":"hi"}"#), None);
        assert_eq!(without_ping(r#"{"content":"hi","message_reference":null}"#), None);
        let quiet = r#"{"content":"hi","message_reference":{"message_id":"1"},"allowed_mentions":{"replied_user":false}}"#;
        assert_eq!(without_ping(quiet), None);
        assert_eq!(without_ping("not json"), None);
        assert!(is_reply(quiet) && !is_reply(r#"{"content":"hi","message_reference":null}"#) && !is_reply("x"));
    }
}
