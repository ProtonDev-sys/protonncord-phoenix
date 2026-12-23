//! AtSomeone: Equicord's plugin of the same name for Phoenix. Each
//! `@someone` in a message you send becomes a mention of someone in the
//! conversation, picked at random: a DM's or group DM's other people, or in
//! a server, the members Discord has sent Phoenix, as Discord's own member
//! store holds them. Bots are left out.
//!
//! The original also lists `@someone` among the mentions Discord suggests
//! as you type; Phoenix's suggestions are not open to plugins.

use protoncord_phoenix_api::{Actions, Host, LogLevel, Plugin, Status, export_plugin};
use protonncord_plugin_kit::{edit_content, outside_code, serde_json::{self, Value}};
use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    sync::mpsc,
    time::Duration,
};

const TITLE: &str = "AtSomeone";
const DESCRIPTION: &str = "Write @someone to mention someone in the conversation at random.";
const WORD: &str = "@someone";
/// How long a send waits for the conversation's members; Phoenix waits on
/// the send hook.
const WAIT: Duration = Duration::from_millis(1500);

fn random_below(bound: usize) -> usize {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos() as u64));
    (hasher.finish() % bound.max(1) as u64) as usize
}

/// The people who may be picked, from the host's JSON.
fn people(members: &str) -> Vec<u64> {
    let Ok(Value::Array(members)) = serde_json::from_str::<Value>(members) else { return Vec::new() };
    members
        .iter()
        .filter(|member| member["bot"] != Value::Bool(true))
        .filter_map(|member| member["id"].as_str()?.parse().ok())
        .collect()
}

/// `text` with each `@someone` outside code made a mention of one of
/// `people`, picked by `pick`: nobody twice before everybody once.
fn mention(text: &str, people: &[u64], mut pick: impl FnMut(usize) -> usize) -> String {
    let mut left = Vec::new();
    outside_code(text, |part| {
        let mut out = String::with_capacity(part.len());
        let mut rest = part;
        while let Some(at) = rest.find(WORD) {
            out.push_str(&rest[..at]);
            // `@someones` is another word.
            let after = &rest[at + WORD.len()..];
            if after.chars().next().is_some_and(char::is_alphanumeric) {
                out.push_str(WORD);
            } else {
                if left.is_empty() {
                    left = people.to_vec();
                }
                let picked = left.swap_remove(pick(left.len()));
                out.push_str(&format!("<@{picked}>"));
            }
            rest = after;
        }
        out.push_str(rest);
        out
    })
}

/// The conversation's people, or `None` when the host does not answer in
/// time.
fn members(host: Host, actions: Actions, channel: u64) -> Option<Vec<u64>> {
    let (send, receive) = mpsc::channel();
    let task = host.tasks().ok()?.spawn(move || {
        let _ = send.send(actions.members(channel));
    });
    let answer = receive.recv_timeout(WAIT).ok();
    if let Ok(task) = task {
        task.detach();
    }
    match answer? {
        Ok(members) => Some(people(&members)),
        Err(status) => {
            host.log(LogLevel::WARN, &format!("could not read the conversation's members: status {status}"));
            None
        }
    }
}

struct AtSomeone {
    host: Host,
}

impl Plugin for AtSomeone {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.host.settings()?.publish_page(TITLE, DESCRIPTION)?;
        let (host, actions) = (self.host, self.host.actions()?);
        self.host.send_hooks()?.set(move |outgoing| {
            if outgoing.message != 0 || !outgoing.body.contains(WORD) {
                return None;
            }
            edit_content(outgoing.body, |text| {
                if !text.contains(WORD) {
                    return None;
                }
                let Some(people) = members(host, actions, outgoing.channel) else {
                    host.log(LogLevel::WARN, "the conversation's members did not come in time; @someone was left as it was");
                    return None;
                };
                if people.is_empty() {
                    host.log(LogLevel::INFO, "no one in this conversation is known yet; @someone was left as it was");
                    return None;
                }
                let changed = mention(text, &people, random_below);
                if changed != text {
                    host.log(LogLevel::INFO, "mentioned someone at random");
                }
                Some(changed)
            })
        })?;
        Ok(())
    }
}

export_plugin! {
    type: AtSomeone,
    id: "protonncord.at-someone",
    name: "AtSomeone",
    version: "0.1.0",
    capabilities: ["send", "actions", "tasks", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_someone_becomes_a_mention() {
        let text = mention("hi @someone and @someone, not `@someone` or @someones", &[10, 20], |count| count - 1);
        assert_eq!(text, "hi <@20> and <@10>, not `@someone` or @someones");
        // Everybody once before anybody twice.
        assert_eq!(mention("@someone @someone @someone", &[10, 20], |_| 0), "<@10> <@20> <@10>");
    }

    #[test]
    fn bots_are_not_picked() {
        let members = r#"[{"id":"1","name":"Ann","bot":false},{"id":"2","name":"Bot","bot":true},{"id":"x"}]"#;
        assert_eq!(people(members), [1]);
        assert!(people("nope").is_empty());
    }
}
