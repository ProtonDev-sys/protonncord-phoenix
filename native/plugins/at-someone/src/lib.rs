//! AtSomeone: Equicord's plugin of the same name for Phoenix. Each
//! `@someone` in a message you send becomes a mention of someone in the
//! conversation, picked at random: a DM's or group DM's other people, or in
//! a server, the members Discord has sent Phoenix, as Discord's own member
//! store holds them. Bots are left out.
//!
//! The original also lists `@someone` among the mentions Discord suggests
//! as you type; Phoenix's suggestions are not open to plugins.

use protoncord_phoenix_api::{Actions, Host, LogLevel, PcStr, Plugin, Status, export_plugin, options::{Options, Row}};
use protonncord_plugin_kit::{edit_content, outside_code, serde_json::{self, Value}};
use std::{
    collections::hash_map::RandomState,
    ffi::c_void,
    hash::{BuildHasher, Hasher},
    sync::{Arc, mpsc},
    time::Duration,
};

const TITLE: &str = "AtSomeone";
const DESCRIPTION: &str = "Mentions someone in the conversation at random.";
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
/// `people`, picked by `pick`.
fn mention(text: &str, people: &[u64], mut pick: impl FnMut(usize) -> usize) -> String {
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
                out.push_str(&format!("<@{}>", people[pick(people.len())]));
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
    options: Arc<Options>,
}

impl Plugin for AtSomeone {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, &[])?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        self.options.set_extra(vec![
            Row::Section { title: "Mentions".into(), subtitle: String::new() },
            Row::Text { title: "@someone".into(), subtitle: "Mentions someone in the conversation, picked at random".into() },
        ])?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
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

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<AtSomeone>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: AtSomeone,
    id: "protonncord.at-someone",
    name: "AtSomeone",
    version: "0.1.0",
    capabilities: ["send", "actions", "tasks", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_someone_becomes_a_mention() {
        let mut picks = [1, 0].into_iter();
        let text = mention("hi @someone and @someone, not `@someone` or @someones", &[10, 20], |_| picks.next().unwrap());
        assert_eq!(text, "hi <@20> and <@10>, not `@someone` or @someones");
    }

    #[test]
    fn bots_are_not_picked() {
        let members = r#"[{"id":"1","name":"Ann","bot":false},{"id":"2","name":"Bot","bot":true},{"id":"x"}]"#;
        assert_eq!(people(members), [1]);
        assert!(people("nope").is_empty());
    }
}
