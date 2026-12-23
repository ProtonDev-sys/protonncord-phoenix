//! The record of messages an account has read, by which a copy, a reused
//! counter or an older version of an edit is told from the message itself.
//! It is looked through for every encrypted row drawn and holds thousands of
//! messages, so it is kept by what is asked of it: a row is compared with
//! the few records that share its message, its counter or its envelope ID,
//! never with all of them.

use protonncord_pcem::{self as pcem, Envelope};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    sync::Arc,
};

/// The most messages remembered; the oldest go first.
pub const MOST: usize = 4096;

/// An envelope's own ID: 16 bytes, or in the oldest format the text of a
/// UUID, which is kept as it was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EnvelopeId {
    Bytes([u8; 16]),
    Uuid([u8; 36]),
}

impl EnvelopeId {
    fn read(text: &str) -> Option<Self> {
        if let Ok(uuid) = <[u8; 36]>::try_from(text.as_bytes()) {
            return uuid::Uuid::parse_str(text).is_ok().then_some(Self::Uuid(uuid));
        }
        pcem::decode_fixed(text).ok().map(Self::Bytes)
    }

    fn text(&self) -> String {
        match self {
            Self::Bytes(bytes) => pcem::encode(bytes),
            Self::Uuid(text) => String::from_utf8_lossy(text).into_owned(),
        }
    }
}

/// What a sender may use only once: the key it was signed with, and under
/// that key its counter and its ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The fingerprint of the key that signed it.
    pub sender: [u8; 32],
    pub counter: u64,
    pub id: EnvelopeId,
}

impl Mark {
    pub fn of(envelope: &Envelope) -> Option<Self> {
        Some(Self {
            sender: pcem::decode_fixed(envelope.fingerprint()).ok()?,
            counter: envelope.counter(),
            id: EnvelopeId::read(envelope.id())?,
        })
    }
}

/// One message read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replay {
    pub channel: u64,
    pub message: u64,
    pub author: u64,
    pub mark: Mark,
    /// SHA-256 of the envelope's text.
    pub digest: [u8; 32],
    pub edited_at: Option<u64>,
    pub seen_at: u64,
}

impl Replay {
    pub fn valid(&self) -> bool {
        // What `pcem::snowflake` asks of an ID's text: 17 digits or more.
        let snowflake = |id: u64| id >= 10_000_000_000_000_000;
        snowflake(self.channel)
            && snowflake(self.message)
            && snowflake(self.author)
            && (1..=pcem::MAX_COUNTER).contains(&self.mark.counter)
            && pcem::timestamp(self.seen_at)
            && self.edited_at.is_none_or(pcem::timestamp)
    }

    fn keys(&self) -> [Key; 3] {
        keys(self.message, &self.mark)
    }
}

/// A record in the vault file, whose fields and their text the old client
/// shares.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored<'a> {
    #[serde(borrow)]
    channel_id: Cow<'a, str>,
    #[serde(borrow)]
    content_digest: Cow<'a, str>,
    counter: u64,
    #[serde(borrow)]
    discord_message_id: Cow<'a, str>,
    #[serde(borrow)]
    envelope_id: Cow<'a, str>,
    edited_at: Option<u64>,
    seen_at: u64,
    #[serde(borrow)]
    sender_fingerprint: Cow<'a, str>,
    #[serde(borrow)]
    sender_user_id: Cow<'a, str>,
}

impl Serialize for Replay {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Stored {
            channel_id: self.channel.to_string().into(),
            content_digest: pcem::encode(self.digest).into(),
            counter: self.mark.counter,
            discord_message_id: self.message.to_string().into(),
            envelope_id: self.mark.id.text().into(),
            edited_at: self.edited_at,
            seen_at: self.seen_at,
            sender_fingerprint: pcem::encode(self.mark.sender).into(),
            sender_user_id: self.author.to_string().into(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Replay {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = Stored::deserialize(deserializer)?;
        let read = || {
            // An ID's text is its number and nothing else: written back, it
            // is the same.
            let id = |text: &str| text.parse::<u64>().ok().filter(|id| pcem::snowflake(text) && id.to_string() == text);
            Some(Self {
                channel: id(&stored.channel_id)?,
                message: id(&stored.discord_message_id)?,
                author: id(&stored.sender_user_id)?,
                mark: Mark {
                    sender: pcem::decode_fixed(&stored.sender_fingerprint).ok()?,
                    counter: stored.counter,
                    id: EnvelopeId::read(&stored.envelope_id)?,
                },
                digest: pcem::decode_fixed(&stored.content_digest).ok()?,
                edited_at: stored.edited_at,
                seen_at: stored.seen_at,
            })
        };
        read().ok_or_else(|| D::Error::custom("invalid replay record"))
    }
}

/// What records are looked up by.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Message(u64),
    Counter([u8; 32], u64),
    Id([u8; 32], EnvelopeId),
}

fn keys(message: u64, mark: &Mark) -> [Key; 3] {
    [Key::Message(message), Key::Counter(mark.sender, mark.counter), Key::Id(mark.sender, mark.id)]
}

#[derive(Clone, Copy)]
struct Slot {
    replay: Replay,
    /// The number of the record before this one under each of its keys, 0
    /// for none. One that was dropped since is `Log::dropped` or lower.
    before: [u64; 3],
}

/// Records are numbered from 1 in the order they were added.
#[derive(Clone, Default)]
struct Log {
    slots: VecDeque<Slot>,
    /// How many were dropped: the number of the last of them.
    dropped: u64,
    /// The number of the newest record under each key.
    newest: HashMap<Key, u64>,
}

/// The records. Nearly all of a `State` is these, and every change to it
/// copies it to save and to publish: the copies share the records until one
/// of them adds to its own.
#[derive(Clone, Default)]
pub struct Records(Arc<Log>);

impl Records {
    pub fn len(&self) -> usize {
        self.0.slots.len()
    }

    /// Every record, the oldest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Replay> {
        self.0.slots.iter().map(|slot| &slot.replay)
    }

    /// The records of `message`, and those of its sender's key with the
    /// counter or the ID in `mark`, the newest first and each once. No other
    /// record can say anything about them.
    pub fn related(&self, message: u64, mark: &Mark) -> impl Iterator<Item = &Replay> {
        let log = &*self.0;
        let mut at = keys(message, mark).map(|key| log.newest.get(&key).copied().unwrap_or(0));
        std::iter::from_fn(move || {
            let number = at.into_iter().max().filter(|&number| number > log.dropped)?;
            let slot = log.slots.get(usize::try_from(number - log.dropped - 1).ok()?)?;
            for (at, before) in at.iter_mut().zip(slot.before) {
                if *at == number {
                    *at = before;
                }
            }
            Some(&slot.replay)
        })
    }

    pub fn push(&mut self, replay: Replay) {
        let log = Arc::make_mut(&mut self.0);
        let number = log.dropped + log.slots.len() as u64 + 1;
        let before = replay.keys().map(|key| log.newest.insert(key, number).unwrap_or(0));
        log.slots.push_back(Slot { replay, before });
        if log.slots.len() > MOST
            && let Some(old) = log.slots.pop_front()
        {
            log.dropped += 1;
            for key in old.replay.keys() {
                if log.newest.get(&key) == Some(&log.dropped) {
                    log.newest.remove(&key);
                }
            }
        }
    }

    /// These records and `others` that are not among them, the ones seen
    /// first going first when there are too many.
    pub fn merged(&self, others: &Self) -> Self {
        let mut all: Vec<Replay> = self.iter().copied().collect();
        let mut known: std::collections::HashSet<_> = all.iter().map(|replay| (replay.message, replay.digest)).collect();
        all.extend(others.iter().filter(|replay| known.insert((replay.message, replay.digest))));
        all.sort_by_key(|replay| replay.seen_at);
        let surplus = all.len().saturating_sub(MOST);
        all.drain(..surplus);
        all.into_iter().collect()
    }
}

impl FromIterator<Replay> for Records {
    fn from_iter<I: IntoIterator<Item = Replay>>(replays: I) -> Self {
        let mut records = Self::default();
        for replay in replays {
            records.push(replay);
        }
        records
    }
}

impl Serialize for Records {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for Records {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A file with more than are kept is refused, not cut.
        let replays = Vec::<Replay>::deserialize(deserializer)?;
        if replays.len() > MOST {
            return Err(D::Error::custom("too many replay records"));
        }
        Ok(replays.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: u64 = 1_250_000_000_000_000_000;

    fn replay(message: u64, sender: u8, counter: u64, id: u8) -> Replay {
        Replay {
            channel: FIRST,
            message: FIRST + message,
            author: FIRST + 7,
            mark: Mark { sender: [sender; 32], counter, id: EnvelopeId::Bytes([id; 16]) },
            digest: [id; 32],
            edited_at: None,
            seen_at: 1_700_000_000_000 + counter,
        }
    }

    /// The records a look through all of them would find.
    fn scanned(records: &Records, message: u64, mark: &Mark) -> Vec<Replay> {
        records
            .iter()
            .rev()
            .filter(|entry| {
                entry.message == message
                    || entry.mark.sender == mark.sender && (entry.mark.counter == mark.counter || entry.mark.id == mark.id)
            })
            .copied()
            .collect()
    }

    #[test]
    fn a_lookup_finds_what_a_look_through_every_record_would() {
        // Few values of each, so that messages, counters and IDs meet in
        // every way, and more records than are kept.
        let mut records = Records::default();
        let mut seed = 1u64;
        let mut next = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        for round in 0..MOST as u64 + 1500 {
            records.push(replay(next(900), next(3) as u8, 1 + next(700), next(200) as u8));
            if round % 97 == 0 || round > MOST as u64 + 1400 {
                let probe = replay(next(900), next(3) as u8, 1 + next(700), next(200) as u8);
                let found: Vec<_> = records.related(probe.message, &probe.mark).copied().collect();
                assert_eq!(found, scanned(&records, probe.message, &probe.mark), "round {round}");
            }
        }
        assert_eq!(records.len(), MOST);
        // Nothing is kept of what was dropped.
        let kept: std::collections::HashSet<_> = records.iter().flat_map(|replay| replay.keys()).collect();
        assert_eq!(records.0.newest.len(), kept.len());
    }

    #[test]
    fn a_copy_adds_to_its_own_records_only() {
        let mut records = Records::default();
        records.push(replay(1, 1, 1, 1));
        let copy = records.clone();
        assert!(Arc::ptr_eq(&records.0, &copy.0));
        records.push(replay(2, 1, 2, 2));
        assert_eq!((records.len(), copy.len()), (2, 1));
    }

    #[test]
    fn records_are_written_as_the_old_client_writes_them() {
        let uuid = "9b2f7c1e-3D4a-4c55-8a10-0123456789ab";
        let text = serde_json::json!([{
            "channelId": "1250000000000000003",
            "contentDigest": pcem::encode([5; 32]),
            "counter": 12,
            "discordMessageId": "1250000000000000004",
            "editedAt": 1_700_000_000_500u64,
            "envelopeId": uuid,
            "seenAt": 1_700_000_000_900u64,
            "senderFingerprint": pcem::encode([6; 32]),
            "senderUserId": "1250000000000000002",
        }, {
            "channelId": "1250000000000000003",
            "contentDigest": pcem::encode([7; 32]),
            "counter": 13,
            "discordMessageId": "1250000000000000005",
            "editedAt": null,
            "envelopeId": pcem::encode([8; 16]),
            "seenAt": 1_700_000_000_901u64,
            "senderFingerprint": pcem::encode([6; 32]),
            "senderUserId": "1250000000000000002",
        }]);
        let records: Records = serde_json::from_str(&text.to_string()).unwrap();
        assert!(records.iter().all(Replay::valid));
        assert_eq!(serde_json::to_value(&records).unwrap(), text);
        // As a value, whose text is not borrowed.
        assert_eq!(serde_json::from_value::<Records>(text.clone()).unwrap().len(), 2);
        for (field, wrong) in [
            ("envelopeId", "short"),
            ("envelopeId", "9b2f7c1e-3D4a-4c55-8a10-0123456789a?"),
            ("contentDigest", "x"),
            ("senderFingerprint", ""),
            ("channelId", "12"),
            ("discordMessageId", "01250000000000000004"),
            ("senderUserId", "99999999999999999999"),
        ] {
            let mut bad = text.clone();
            bad[0][field] = wrong.into();
            assert!(serde_json::from_value::<Records>(bad).is_err(), "{field}: {wrong}");
        }
    }

    #[test]
    fn merging_keeps_each_record_once_and_the_ones_seen_last() {
        let here: Records = (0..3000).map(|n| replay(n, 1, 1 + n, (n % 251) as u8)).collect();
        let there: Records = (2000..5000).map(|n| replay(n, 1, 1 + n, (n % 251) as u8)).collect();
        let merged = here.merged(&there);
        assert_eq!(merged.len(), MOST);
        let messages: Vec<_> = merged.iter().map(|replay| replay.message - FIRST).collect();
        assert_eq!(messages, (5000 - MOST as u64..5000).collect::<Vec<_>>());
    }
}
