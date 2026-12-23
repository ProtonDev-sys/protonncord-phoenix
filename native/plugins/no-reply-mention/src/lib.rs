//! NoReplyMention: Vencord's plugin of the same name for Phoenix. Replies
//! you send do not ping the person you reply to. The change is made to the
//! message as it leaves: Discord's `allowed_mentions.replied_user` is set to
//! false, so mentions written in the text still ping.

use protoncord_phoenix_api::{Host, LogLevel, Plugin, Status, export_plugin};
use protonncord_plugin_kit::serde_json::{self, Map, Value, json};

const TITLE: &str = "NoReplyMention";
const DESCRIPTION: &str = "Replies you send do not ping the person you reply to.";

/// What to do with a message on its way out.
#[derive(Debug, PartialEq)]
enum Ping {
    /// It is not a reply.
    None,
    /// A reply that pings no one already.
    Off,
    /// A reply, as it is without its ping.
    Taken(String),
}

fn take_ping(body: &str) -> Ping {
    // Most messages are not replies.
    if !body.contains("message_reference") {
        return Ping::None;
    }
    let Ok(Value::Object(mut fields)) = serde_json::from_str(body) else { return Ping::None };
    // A forward refers to its message too, as type 1.
    let is_reply = |reference: &Value| reference.get("message_id").is_some() && reference.get("type").and_then(Value::as_u64) != Some(1);
    if !fields.get("message_reference").is_some_and(is_reply) {
        return Ping::None;
    }
    match fields.get_mut("allowed_mentions") {
        Some(Value::Object(allowed)) => {
            if allowed.get("replied_user") == Some(&Value::Bool(false)) {
                return Ping::Off;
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
    Ping::Taken(Value::Object(fields).to_string())
}

struct NoReplyMention {
    host: Host,
}

impl Plugin for NoReplyMention {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.host.settings()?.publish_page(TITLE, DESCRIPTION)?;
        let host = self.host;
        self.host.send_hooks()?.set(move |outgoing| {
            // An edit never pings again.
            if outgoing.message != 0 {
                return None;
            }
            match take_ping(outgoing.body) {
                Ping::None => None,
                Ping::Off => {
                    host.log(LogLevel::INFO, "a reply that pings no one already");
                    None
                }
                Ping::Taken(body) => {
                    host.log(LogLevel::INFO, "took the ping off a reply");
                    Some(body)
                }
            }
        })
    }
}

export_plugin! {
    type: NoReplyMention,
    id: "protonncord.no-reply-mention",
    name: "NoReplyMention",
    version: "0.1.0",
    capabilities: ["send", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(body: &str) -> Value {
        let Ping::Taken(changed) = take_ping(body) else { panic!("the ping stays on {body}") };
        serde_json::from_str::<Value>(&changed).unwrap()["allowed_mentions"].clone()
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
        assert_eq!(take_ping(r#"{"content":"hi"}"#), Ping::None);
        assert_eq!(take_ping(r#"{"content":"hi","message_reference":null}"#), Ping::None);
        assert_eq!(take_ping(r#"{"content":"","message_reference":{"type":1,"message_id":"1"}}"#), Ping::None);
        assert_eq!(take_ping("message_reference, not json"), Ping::None);
        let quiet = r#"{"content":"hi","message_reference":{"message_id":"1"},"allowed_mentions":{"replied_user":false}}"#;
        assert_eq!(take_ping(quiet), Ping::Off);
    }
}
