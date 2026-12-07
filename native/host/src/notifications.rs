//! Plugins' rules for Phoenix's own notifications: users whose messages
//! never ping, DMs that ping once until read, and calls that never ring.
//! Phoenix asks the hooks in `blocked_messages` whether a message notifies,
//! plays a sound, and counts toward unread badges; those hooks ask here
//! too. Calls are taken out of `CALL_CREATE` and `CALL_UPDATE` before
//! Phoenix applies them (see [`unring`]).

use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// What Phoenix is deciding about a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Path {
    /// A desktop notification.
    Notify,
    /// The message sound.
    Sound,
    /// Unread and mention counts.
    Badge,
}

/// One plugin's rules.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Rules {
    /// Users whose messages never notify, sound or count toward badges.
    silenced: HashSet<u64>,
    /// DMs that notify once until read.
    once_dms: bool,
    /// Group DMs that notify once until read.
    once_groups: bool,
    /// Users and private conversations whose calls never ring.
    calls: HashSet<u64>,
}

impl Rules {
    /// `{"silence": ["id", ...], "once": {"dms": bool, "groups": bool},
    /// "ignore_calls": ["id", ...]}`.
    pub(crate) fn parse(json: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(json).ok()?;
        let object = value.as_object()?;
        if object.keys().any(|key| !matches!(key.as_str(), "silence" | "once" | "ignore_calls")) {
            return None;
        }
        let ids = |key: &str| -> Option<HashSet<u64>> {
            match &value[key] {
                Value::Null => Some(HashSet::new()),
                Value::Array(ids) => ids
                    .iter()
                    .map(|id| id.as_str().and_then(|id| id.parse::<u64>().ok()).filter(|&id| id != 0))
                    .collect::<Option<_>>(),
                _ => None,
            }
        };
        let silenced = ids("silence")?;
        let calls = ids("ignore_calls")?;
        let once = |kind: &str| value["once"][kind].as_bool().unwrap_or(false);
        (silenced.len() <= MOST_SILENCED && calls.len() <= MOST_SILENCED)
            .then(|| Self { silenced, once_dms: once("dms"), once_groups: once("groups"), calls })
    }

    fn is_empty(&self) -> bool {
        self.silenced.is_empty() && !self.once_dms && !self.once_groups && self.calls.is_empty()
    }
}

/// The most users one plugin may silence, and the most users and
/// conversations whose calls it may ignore.
const MOST_SILENCED: usize = 1000;

static RULES: RwLock<BTreeMap<u64, Rules>> = RwLock::new(BTreeMap::new());
static ANY: AtomicBool = AtomicBool::new(false);
/// Whether any plugin ignores calls.
static CALLS: AtomicBool = AtomicBool::new(false);
/// Logged once, the first time Phoenix asks with rules set.
static ASKED: AtomicBool = AtomicBool::new(false);
/// Private conversations that pinged since they were last read: the
/// message that pinged.
static PINGED: std::sync::LazyLock<Mutex<HashMap<u64, u64>>> = std::sync::LazyLock::new(Default::default);

/// Replaces one plugin generation's rules.
pub(crate) fn set(owner: u64, rules: Rules) {
    let mut all = RULES.write().unwrap_or_else(PoisonError::into_inner);
    let summary = format!(
        "{} silenced users, one ping per DM: {}, calls ignored from {}",
        rules.silenced.len(),
        match (rules.once_dms, rules.once_groups) {
            (true, true) => "DMs and group DMs",
            (true, false) => "DMs",
            (false, true) => "group DMs",
            (false, false) => "off",
        },
        rules.calls.len(),
    );
    if rules.is_empty() {
        all.remove(&owner);
    } else {
        all.insert(owner, rules);
    }
    ANY.store(!all.is_empty(), Ordering::Release);
    CALLS.store(all.values().any(|rules| !rules.calls.is_empty()), Ordering::Release);
    drop(all);
    crate::log("notifications", "INFO", &format!("a plugin set notification rules: {summary}"));
}

/// Drops an unloaded plugin's rules.
pub(crate) fn revoke(owner: u64) {
    let mut all = RULES.write().unwrap_or_else(PoisonError::into_inner);
    if all.remove(&owner).is_some() {
        ANY.store(!all.is_empty(), Ordering::Release);
        CALLS.store(all.values().any(|rules| !rules.calls.is_empty()), Ordering::Release);
    }
}

/// Whether any plugin ignores calls.
pub(crate) fn ignores_calls() -> bool {
    CALLS.load(Ordering::Acquire)
}

/// Takes the account out of who a call is ringing, in a `CALL_CREATE` or
/// `CALL_UPDATE` Phoenix is about to apply, when a plugin ignores calls in
/// its conversation, or in a DM with the person it lists. `recipients`
/// gives the people in a private conversation, as far as the host knows;
/// when it knows none, the one other person already in the call stands for
/// them. The JSON is changed in place: the account's ID and a comma beside
/// it become spaces, so the text keeps its length and stays Phoenix's.
/// Returns whether it changed.
pub(crate) fn unring(json: &mut [u8], account: u64, recipients: impl Fn(u64) -> Vec<u64>) -> bool {
    if account == 0 || !ignores_calls() {
        return false;
    }
    let Ok(call) = serde_json::from_slice::<Value>(json) else { return false };
    let me = account.to_string();
    let ringing = call["ringing"].as_array().is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(me.as_str())));
    if !ringing {
        return false;
    }
    let Some(channel) = call["channel_id"].as_str().and_then(|id| id.parse::<u64>().ok()) else { return false };
    let others = |mut users: Vec<u64>| {
        users.retain(|&user| user != account);
        users.sort_unstable();
        users.dedup();
        users
    };
    let mut with = others(recipients(channel));
    if with.is_empty() {
        with = others(
            call["voice_states"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|state| state["user_id"].as_str().and_then(|id| id.parse::<u64>().ok()))
                .collect(),
        );
    }
    // A person listed is ignored in a DM with them, not in a group.
    let person = (with.len() == 1).then(|| with[0]);
    let all = RULES.read().unwrap_or_else(PoisonError::into_inner);
    let ignored = all.values().any(|rules| rules.calls.contains(&channel) || person.is_some_and(|user| rules.calls.contains(&user)));
    drop(all);
    ignored && blank_ringing(json, &me, &call)
}

/// Blanks `me` out of the top-level `ringing` array of `json`, which parses
/// as `call`, and checks that what is left is the same call less that one
/// ID. Leaves `json` as it was when it cannot.
fn blank_ringing(json: &mut [u8], me: &str, call: &Value) -> bool {
    let skip = |json: &[u8], mut cursor: usize| {
        while json.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor += 1;
        }
        cursor
    };
    let original = json.to_vec();
    let quoted = format!("\"{me}\"");
    let key = b"\"ringing\"";
    let mut from = 0;
    while let Some(at) = find(&json[from..], key).map(|at| from + at) {
        from = at + key.len();
        // `"ringing"`, spaces, `:`, spaces, `[`.
        let colon = skip(json, from);
        if json.get(colon) != Some(&b':') {
            continue;
        }
        let open = skip(json, colon + 1);
        if json.get(open) != Some(&b'[') {
            continue;
        }
        let Some(close) = json[open..].iter().position(|&byte| byte == b']').map(|close| open + close) else { break };
        let Some(start) = find(&json[open..close], quoted.as_bytes()).map(|start| open + start) else { continue };
        let end = start + quoted.len();
        // With the comma after it, or else the one before it.
        let after = skip(json, end);
        let (start, end) = if json.get(after) == Some(&b',') {
            (start, after + 1)
        } else {
            let mut before = start;
            while before > open + 1 && json[before - 1].is_ascii_whitespace() {
                before -= 1;
            }
            if json[before - 1] == b',' { (before - 1, end) } else { (start, end) }
        };
        json[start..end].fill(b' ');
        let mut expected = call.clone();
        if let Some(ids) = expected["ringing"].as_array_mut() {
            ids.retain(|id| id.as_str() != Some(me));
        }
        if serde_json::from_slice::<Value>(json).is_ok_and(|now| now == expected) {
            return true;
        }
        json.copy_from_slice(&original);
    }
    false
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Whether any rule asks to watch reads.
pub(crate) fn active() -> bool {
    ANY.load(Ordering::Acquire)
}

/// Whether the plugins' rules keep a message by `author` in `channel` from
/// `path`. `kind` is the conversation's channel type, if known.
pub(crate) fn mutes(path: Path, author: u64, channel: u64, message: u64, kind: Option<i64>) -> bool {
    if !active() {
        return false;
    }
    if !ASKED.swap(true, Ordering::AcqRel) {
        crate::log("notifications", "INFO", "Phoenix asked the notification rules about a message");
    }
    let all = RULES.read().unwrap_or_else(PoisonError::into_inner);
    if all.values().any(|rules| rules.silenced.contains(&author)) {
        return true;
    }
    let once = match kind {
        Some(1) => all.values().any(|rules| rules.once_dms),
        Some(3) => all.values().any(|rules| rules.once_groups),
        _ => false,
    };
    drop(all);
    if !once || path == Path::Badge || channel == 0 {
        return false;
    }
    let mut pinged = PINGED.lock().unwrap_or_else(PoisonError::into_inner);
    once_per_read(&mut pinged, channel, message)
}

/// Whether a ping for `message` waits for the conversation to be read: the
/// first message since then pings, and its sound with it.
fn once_per_read(pinged: &mut HashMap<u64, u64>, channel: u64, message: u64) -> bool {
    match pinged.get(&channel) {
        Some(&first) => first != message,
        None => {
            if pinged.len() >= 2048 {
                pinged.clear();
            }
            pinged.insert(channel, message);
            false
        }
    }
}

/// The account read `channel`, or wrote in it: its next message pings.
pub(crate) fn read(channel: u64) {
    if channel != 0 && active() {
        PINGED.lock().unwrap_or_else(PoisonError::into_inner).remove(&channel);
    }
}

/// The conversation a read receipt Phoenix sends is for:
/// `/channels/{channel}/messages/{message}/ack`.
pub(crate) fn acked(path: &str) -> Option<u64> {
    let path = path.split('?').next()?;
    let rest = &path[path.find("/channels/")? + "/channels/".len()..];
    let mut parts = rest.split('/');
    let channel = parts.next()?.parse::<u64>().ok()?;
    (parts.next()? == "messages" && parts.next()?.parse::<u64>().is_ok() && parts.next()? == "ack" && parts.next().is_none())
        .then_some(channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_read_and_checked() {
        let rules = Rules::parse(r#"{"silence":["40","41"],"once":{"dms":true}}"#).unwrap();
        assert_eq!(rules.silenced, HashSet::from([40, 41]));
        assert!(rules.once_dms && !rules.once_groups);
        assert_eq!(Rules::parse("{}"), Some(Rules::default()));
        assert_eq!(Rules::parse(r#"{"ignore_calls":["50"]}"#).unwrap().calls, HashSet::from([50]));
        for bad in [
            r#"{"silence":[40]}"#,
            r#"{"silence":"40"}"#,
            r#"{"other":1}"#,
            "[]",
            "not json",
            r#"{"silence":["0"]}"#,
            r#"{"ignore_calls":[50]}"#,
        ] {
            assert_eq!(Rules::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_ignored_call_does_not_ring_the_account() {
        let ring = |json: &str, me: &str| {
            let call: Value = serde_json::from_str(json).unwrap();
            let mut bytes = json.as_bytes().to_vec();
            let changed = blank_ringing(&mut bytes, me, &call);
            let after: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(bytes.len(), json.len());
            (changed, after["ringing"].clone(), after)
        };
        let (changed, ringing, after) = ring(r#"{"channel_id":"9","ringing":["7"],"region":"x"}"#, "7");
        assert!(changed);
        assert_eq!(ringing, serde_json::json!([]));
        assert_eq!(after["region"], "x");
        let (_, ringing, _) = ring(r#"{"ringing": [ "7" , "8" ],"channel_id":"9"}"#, "7");
        assert_eq!(ringing, serde_json::json!(["8"]));
        let (_, ringing, _) = ring(r#"{"ringing":["8","7"],"channel_id":"9"}"#, "7");
        assert_eq!(ringing, serde_json::json!(["8"]));
        let (_, ringing, _) = ring(r#"{"ringing":["8","7","6"],"channel_id":"9"}"#, "7");
        assert_eq!(ringing, serde_json::json!(["8", "6"]));
        // Another ID that ends the same is left.
        let (changed, ringing, _) = ring(r#"{"ringing":["17"]}"#, "7");
        assert!(!changed);
        assert_eq!(ringing, serde_json::json!(["17"]));
        // A "ringing" deeper in is not the call's.
        let (changed, ringing, after) = ring(r#"{"x":{"ringing":["7"]},"ringing":["7"]}"#, "7");
        assert!(changed);
        assert_eq!(ringing, serde_json::json!([]));
        assert_eq!(after["x"]["ringing"], serde_json::json!(["7"]));
    }

    #[test]
    fn only_ignored_conversations_and_people_lose_their_ring() {
        set(1, Rules::parse(r#"{"ignore_calls":["5"]}"#).unwrap());
        let unrung = |json: &str, recipients: Vec<u64>| {
            let mut bytes = json.as_bytes().to_vec();
            unring(&mut bytes, 7, |_| recipients.clone())
        };
        // The DM's other person is ignored.
        assert!(unrung(r#"{"channel_id":"9","ringing":["7"]}"#, vec![5, 7]));
        // The conversation itself is ignored.
        assert!(unrung(r#"{"channel_id":"5","ringing":["7"]}"#, vec![]));
        // An unknown conversation, with the person already in the call.
        assert!(unrung(r#"{"channel_id":"9","ringing":["7"],"voice_states":[{"user_id":"5"}]}"#, vec![]));
        // A group with them in it, someone else, or a call that is not
        // ringing the account.
        assert!(!unrung(r#"{"channel_id":"9","ringing":["7"]}"#, vec![5, 6, 7]));
        assert!(!unrung(r#"{"channel_id":"9","ringing":["7"],"voice_states":[{"user_id":"5"}]}"#, vec![6, 8, 7]));
        assert!(!unrung(r#"{"channel_id":"9","ringing":["7"]}"#, vec![6, 7]));
        assert!(!unrung(r#"{"channel_id":"5","ringing":["8"]}"#, vec![]));
        set(1, Rules::default());
        assert!(!unrung(r#"{"channel_id":"5","ringing":["7"]}"#, vec![]));
    }

    #[test]
    fn a_conversation_pings_once_until_read() {
        let mut pinged = HashMap::new();
        assert!(!once_per_read(&mut pinged, 20, 1));
        // The same message's sound comes with its notification.
        assert!(!once_per_read(&mut pinged, 20, 1));
        assert!(once_per_read(&mut pinged, 20, 2));
        assert!(!once_per_read(&mut pinged, 21, 3));
        pinged.remove(&20);
        assert!(!once_per_read(&mut pinged, 20, 4));
    }

    #[test]
    fn read_receipts_name_their_conversation() {
        assert_eq!(acked("/api/v9/channels/20/messages/30/ack"), Some(20));
        assert_eq!(acked("/channels/20/messages/30/ack?x=1"), Some(20));
        assert_eq!(acked("/channels/20/messages/30"), None);
        assert_eq!(acked("/channels/20/messages/30/ack/more"), None);
        assert_eq!(acked("/guilds/20/ack"), None);
    }
}
