//! Plugins' rules for Phoenix's own notifications: users whose messages
//! never ping, and DMs that ping once until read. Phoenix asks the hooks in
//! `blocked_messages` whether a message notifies, plays a sound, and counts
//! toward unread badges; those hooks ask here too.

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
}

impl Rules {
    /// `{"silence": ["id", ...], "once": {"dms": bool, "groups": bool}}`.
    pub(crate) fn parse(json: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(json).ok()?;
        let object = value.as_object()?;
        if object.keys().any(|key| key != "silence" && key != "once") {
            return None;
        }
        let silenced = match &value["silence"] {
            Value::Null => HashSet::new(),
            Value::Array(ids) => {
                ids.iter().map(|id| id.as_str().and_then(|id| id.parse::<u64>().ok()).filter(|&id| id != 0)).collect::<Option<_>>()?
            }
            _ => return None,
        };
        let once = |kind: &str| value["once"][kind].as_bool().unwrap_or(false);
        (silenced.len() <= MOST_SILENCED).then(|| Self { silenced, once_dms: once("dms"), once_groups: once("groups") })
    }

    fn is_empty(&self) -> bool {
        self.silenced.is_empty() && !self.once_dms && !self.once_groups
    }
}

/// The most users one plugin may silence.
const MOST_SILENCED: usize = 1000;

static RULES: RwLock<BTreeMap<u64, Rules>> = RwLock::new(BTreeMap::new());
static ANY: AtomicBool = AtomicBool::new(false);
/// Logged once, the first time Phoenix asks with rules set.
static ASKED: AtomicBool = AtomicBool::new(false);
/// Private conversations that pinged since they were last read: the
/// message that pinged.
static PINGED: std::sync::LazyLock<Mutex<HashMap<u64, u64>>> = std::sync::LazyLock::new(Default::default);

/// Replaces one plugin generation's rules.
pub(crate) fn set(owner: u64, rules: Rules) {
    let mut all = RULES.write().unwrap_or_else(PoisonError::into_inner);
    let summary = format!(
        "{} silenced users, one ping per DM: {}",
        rules.silenced.len(),
        match (rules.once_dms, rules.once_groups) {
            (true, true) => "DMs and group DMs",
            (true, false) => "DMs",
            (false, true) => "group DMs",
            (false, false) => "off",
        }
    );
    if rules.is_empty() {
        all.remove(&owner);
    } else {
        all.insert(owner, rules);
    }
    ANY.store(!all.is_empty(), Ordering::Release);
    drop(all);
    crate::log("notifications", "INFO", &format!("a plugin set notification rules: {summary}"));
}

/// Drops an unloaded plugin's rules.
pub(crate) fn revoke(owner: u64) {
    let mut all = RULES.write().unwrap_or_else(PoisonError::into_inner);
    if all.remove(&owner).is_some() {
        ANY.store(!all.is_empty(), Ordering::Release);
    }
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
        for bad in [r#"{"silence":[40]}"#, r#"{"silence":"40"}"#, r#"{"other":1}"#, "[]", "not json", r#"{"silence":["0"]}"#] {
            assert_eq!(Rules::parse(bad), None, "{bad}");
        }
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
