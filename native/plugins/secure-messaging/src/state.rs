//! Trust, conversation selection and replay records. The serialized fields
//! shared with the old client keep the same names for read-only import.

use protonncord_pcem::{self as pcem, Envelope, Identity, PublicIdentity};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

const MAX_HISTORY: usize = 4;
const MAX_PEERS: usize = 2000;
const MAX_CONVERSATIONS: usize = 2000;
const MAX_REPLAY: usize = 4096;
const MAX_PENDING: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ChannelStatus {
    Off = 0,
    On = 1,
    NeedsReview = 2,
    Unverified = 3,
    Locked = 4,
    Failed = 5,
    /// Protected, with sending paused by the user until Resume.
    Paused = 6,
    Busy = 7,
    Unavailable = 8,
    Unsaved = 9,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Kind {
    Dm,
    GroupDm,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub kind: Kind,
    pub participant_user_ids: Vec<String>,
}

impl Snapshot {
    pub fn valid(&self, local: &str) -> bool {
        let ids = &self.participant_user_ids;
        (1..=pcem::MAX_RECIPIENTS).contains(&ids.len())
            && (self.kind != Kind::Dm || ids.len() == 1)
            && ids.iter().all(|id| pcem::snowflake(id) && id != local)
            && ids.windows(2).all(|pair| pair[0] < pair[1])
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub identity: PublicIdentity,
    pub announced_at: u64,
    pub trusted_at: u64,
    #[serde(default)]
    pub key_changed: bool,
    pub key_changed_at: Option<u64>,
    pub published_at: Option<u64>,
}

impl Peer {
    /// When the trusted key had been posted by: a key posted no later is
    /// older than it. The old client's vault does not say when a key was
    /// posted, only when its owner made the announcement.
    fn known_since(&self) -> u64 {
        self.published_at.unwrap_or(self.announced_at)
    }
}

/// Why an account cannot read an envelope as the message its author posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// It is not what its author signed, or was not written there.
    Damaged,
    /// The account sent it with a key it does not have here.
    OwnOtherKey,
    /// Its author's key was never verified.
    Unverified,
    /// Its author's key is another than the ones verified.
    UnknownKey,
    /// It was sealed for others.
    NotForYou,
    /// It was sealed for the account, with a key it does not have here.
    OtherKeyOfYours,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoricalPeer {
    identity: PublicIdentity,
    announced_at: u64,
    retired_at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoricalLocal {
    identity: Identity,
    retired_at: u64,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Selected {
    pub user_id: String,
    pub fingerprint: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Review {
    LocalIdentityChanged,
    ParticipantChanged,
    UnverifiedRecipients,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    /// Protection remains requested while review blocks sends.
    pub enabled: bool,
    pub review_required: Option<Review>,
    pub selected_recipients: Vec<Selected>,
    pub updated_at: u64,
    /// Sending paused by the user. Phoenix's alone: the old client's vault
    /// is only read, and a pause also sets `review_required`, which blocks
    /// sends in Phoenix builds that do not know this field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
}

impl Conversation {
    pub fn protected(&self) -> bool {
        self.enabled || self.review_required.is_some() || self.paused
    }
}

/// What a key announcement is to the account reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyStatus {
    /// The key the account trusts for its owner.
    Verified,
    /// This pin has a pending replacement.
    Suspended,
    /// Not yet trusted, and its owner has no trusted key.
    Unverified,
    /// A new key from someone whose older key is trusted.
    Changed,
    /// A key older than the one trusted, or one its owner replaced.
    Older,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub identity: PublicIdentity,
    announced_at: u64,
    pub(super) published_at: u64,
    seen_at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Replay {
    channel_id: String,
    content_digest: String,
    counter: u64,
    discord_message_id: String,
    envelope_id: String,
    edited_at: Option<u64>,
    seen_at: u64,
    sender_fingerprint: String,
    sender_user_id: String,
}

/// The replay records. Nearly all of a `State` is these, and every change
/// copies it twice, to save and to publish: the copies share the records
/// until one of them adds to its own.
#[derive(Clone, Default)]
struct Records(Arc<VecDeque<Replay>>);

impl std::ops::Deref for Records {
    type Target = VecDeque<Replay>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Records {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl Serialize for Records {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Records {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        VecDeque::deserialize(deserializer).map(|records| Self(Arc::new(records)))
    }
}

impl Replay {
    fn matches(&self, input: &Incoming<'_>, envelope: &Envelope, digest: &str) -> bool {
        self.channel_id == input.channel
            && self.sender_user_id == input.author
            && self.sender_fingerprint == envelope.fingerprint()
            && self.counter == envelope.counter()
            && self.envelope_id == envelope.id()
            && self.content_digest == digest
            && self.edited_at == input.edited
    }
}

/// The projector runs concurrently and can see rows before a history page.
/// Bind authenticated envelopes immediately, without writing on every draw.
/// All published snapshots of one open vault share this bounded window.
#[derive(Default)]
struct LiveRows {
    order: VecDeque<(String, u64, String, u64)>,
    counters: HashMap<(String, u64), (u64, [u8; 32])>,
    ids: HashSet<(String, String)>,
    latest: HashMap<(String, u64), u64>,
}

impl LiveRows {
    // Some(true) is a redraw, Some(false) is a conflicting record.
    fn known(&self, message: u64, envelope: &Envelope, wire: &str) -> Option<bool> {
        let sender = envelope.fingerprint().to_owned();
        let counter = envelope.counter();
        if self.latest.get(&(sender.clone(), message)).is_some_and(|seen| *seen > counter) {
            return Some(false);
        }
        if let Some((id, digest)) = self.counters.get(&(sender.clone(), counter)) {
            return Some(*id == message && *digest == <[u8; 32]>::from(Sha256::digest(wire.as_bytes())));
        }
        self.ids.contains(&(sender, envelope.id().to_owned())).then_some(false)
    }

    fn claim(&mut self, message: u64, envelope: &Envelope, wire: &str) -> bool {
        if let Some(allowed) = self.known(message, envelope, wire) {
            return allowed;
        }
        let sender = envelope.fingerprint().to_owned();
        let counter = envelope.counter();
        let id = envelope.id().to_owned();
        let digest: [u8; 32] = Sha256::digest(wire.as_bytes()).into();
        let row = (sender.clone(), message);
        let key = (sender.clone(), counter);
        self.counters.insert(key, (message, digest));
        self.ids.insert((sender.clone(), id.clone()));
        self.latest.insert(row, counter);
        self.order.push_back((sender, counter, id, message));
        if self.order.len() > MAX_REPLAY {
            let (sender, counter, id, message) = self.order.pop_front().unwrap();
            self.counters.remove(&(sender.clone(), counter));
            self.ids.remove(&(sender.clone(), id));
            let row = (sender, message);
            if self.latest.get(&row) == Some(&counter) {
                self.latest.remove(&row);
            }
        }
        true
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub identity: Identity,
    pub conversations: BTreeMap<String, Conversation>,
    pub trusted_peers: BTreeMap<String, Peer>,
    pub send_counter: u64,
    #[serde(default)]
    identity_history: BTreeMap<String, HistoricalLocal>,
    #[serde(default)]
    peer_identity_history: BTreeMap<String, BTreeMap<String, HistoricalPeer>>,
    replay_cache: Records,
    #[serde(skip)]
    live_rows: Arc<Mutex<LiveRows>>,
    #[serde(default)]
    candidates: BTreeMap<String, Candidate>,
    #[serde(default)]
    pub shared_identity: bool,
    /// This account shows previews of links in messages it opens, which
    /// sends those links to Discord. Off in older vaults.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub link_previews: bool,
    /// Local to this Phoenix account. Older vaults keep Windows previews off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notification_previews: bool,
}

pub struct Incoming<'a> {
    pub channel: &'a str,
    pub author: &'a str,
    pub message: &'a str,
    pub content: &'a str,
    pub created: u64,
    pub edited: Option<u64>,
}

impl Incoming<'_> {
    pub fn published(&self) -> u64 {
        self.edited.unwrap_or(self.created)
    }

    fn predates(&self, envelope: &Envelope, retirement: u64) -> bool {
        self.published() < retirement && envelope.timestamp() < retirement
    }
}

fn fingerprint(value: &str) -> bool {
    pcem::decode_fixed::<32>(value).is_ok()
}

fn history_valid(value: u64) -> bool {
    value <= pcem::MAX_COUNTER
}

impl State {
    pub fn new(identity: Identity) -> Self {
        Self {
            identity,
            conversations: BTreeMap::new(),
            trusted_peers: BTreeMap::new(),
            send_counter: 0,
            identity_history: BTreeMap::new(),
            peer_identity_history: BTreeMap::new(),
            replay_cache: Records::default(),
            live_rows: Default::default(),
            candidates: BTreeMap::new(),
            shared_identity: false,
            link_previews: false,
            notification_previews: false,
        }
    }

    pub fn validate(&self, local: &str) -> Result<(), pcem::Error> {
        self.identity.validate()?;
        if self.send_counter > pcem::MAX_COUNTER
            || self.trusted_peers.len() > MAX_PEERS
            || self.conversations.len() > MAX_CONVERSATIONS
            || self.identity_history.len() > MAX_HISTORY
            || self.peer_identity_history.len() > MAX_PEERS
            || self.replay_cache.len() > MAX_REPLAY
            || self.candidates.len() > MAX_PENDING
        {
            return Err(pcem::Error::Format);
        }
        for (id, peer) in &self.trusted_peers {
            peer.identity.validate()?;
            if id != &peer.identity.user_id
                || id == local
                || !pcem::timestamp(peer.announced_at)
                || !pcem::timestamp(peer.trusted_at)
                || peer.published_at.is_some_and(|time| !pcem::timestamp(time))
                || peer
                    .key_changed_at
                    .is_some_and(|time| !peer.key_changed || !history_valid(time))
            {
                return Err(pcem::Error::Format);
            }
        }
        for (fingerprint, local_identity) in &self.identity_history {
            local_identity.identity.validate()?;
            if &local_identity.identity.public(local)?.fingerprint != fingerprint
                || !history_valid(local_identity.retired_at)
            {
                return Err(pcem::Error::Format);
            }
        }
        for (id, history) in &self.peer_identity_history {
            if !pcem::snowflake(id)
                || id == local
                || history.is_empty()
                || history.len() > MAX_HISTORY
            {
                return Err(pcem::Error::Format);
            }
            for (fingerprint, peer) in history {
                peer.identity.validate()?;
                if &peer.identity.user_id != id
                    || &peer.identity.fingerprint != fingerprint
                    || !pcem::timestamp(peer.announced_at)
                    || !history_valid(peer.retired_at)
                {
                    return Err(pcem::Error::Format);
                }
            }
        }
        for (id, conversation) in &self.conversations {
            let selected = &conversation.selected_recipients;
            if !pcem::snowflake(id)
                || !pcem::timestamp(conversation.updated_at)
                || !conversation.snapshot.valid(local)
                || selected.len() > pcem::MAX_RECIPIENTS
                || !selected
                    .windows(2)
                    .all(|pair| pair[0].user_id < pair[1].user_id)
                || !selected.iter().all(|entry| {
                    conversation
                        .snapshot
                        .participant_user_ids
                        .contains(&entry.user_id)
                        && (entry.fingerprint.is_empty() || fingerprint(&entry.fingerprint))
                })
            {
                return Err(pcem::Error::Format);
            }
        }
        for (id, candidate) in &self.candidates {
            candidate.identity.validate()?;
            if &candidate.identity.user_id != id
                || id == local
                || !pcem::timestamp(candidate.announced_at)
                || !pcem::timestamp(candidate.seen_at)
                || !pcem::timestamp(candidate.published_at)
            {
                return Err(pcem::Error::Format);
            }
        }
        for replay in self.replay_cache.iter() {
            if !pcem::snowflake(&replay.channel_id)
                || !pcem::snowflake(&replay.discord_message_id)
                || !pcem::snowflake(&replay.sender_user_id)
                || !(1..=pcem::MAX_COUNTER).contains(&replay.counter)
                || !pcem::timestamp(replay.seen_at)
                || replay
                    .edited_at
                    .is_some_and(|edited| !pcem::timestamp(edited))
                || !fingerprint(&replay.content_digest)
                || !fingerprint(&replay.sender_fingerprint)
                || !(pcem::decode_fixed::<16>(&replay.envelope_id).is_ok()
                    || replay.envelope_id.len() == 36
                        && uuid::Uuid::parse_str(&replay.envelope_id).is_ok())
            {
                return Err(pcem::Error::Format);
            }
        }
        Ok(())
    }

    pub fn channel_status(&self, channel: &str) -> ChannelStatus {
        let Some(c) = self.conversations.get(channel) else {
            return ChannelStatus::Off;
        };
        // Members who changed need no review: see `follow_members`. Vaults of
        // earlier versions, and the old client's, may still ask for one.
        match c.review_required {
            Some(Review::LocalIdentityChanged) => return ChannelStatus::NeedsReview,
            Some(Review::UnverifiedRecipients) if !c.paused => return ChannelStatus::Unverified,
            _ => {}
        }
        if !c.protected() {
            return ChannelStatus::Off;
        }
        // Status is checked on every poll. Don't allocate or copy public keys
        // here, and don't scan the full roster for every selected recipient.
        let mut ready = !c.selected_recipients.is_empty();
        for entry in &c.selected_recipients {
            let Some(peer) = self.trusted_peers.get(&entry.user_id) else {
                ready = false;
                continue;
            };
            if peer.key_changed {
                return if c.paused { ChannelStatus::Unverified } else { ChannelStatus::NeedsReview };
            }
            ready &= peer.identity.fingerprint == entry.fingerprint;
        }
        if !ready { ChannelStatus::Unverified }
        else if c.paused { ChannelStatus::Paused }
        else { ChannelStatus::On }
    }

    pub fn selected(&self, channel: &str) -> Option<Vec<PublicIdentity>> {
        let c = self.conversations.get(channel)?;
        if c.selected_recipients.is_empty() {
            return None;
        }
        c.selected_recipients
            .iter()
            .map(|entry| {
                let peer = self.trusted_peers.get(&entry.user_id)?;
                (!peer.key_changed && peer.identity.fingerprint == entry.fingerprint)
                    .then(|| peer.identity.clone())
            })
            .collect()
    }

    pub fn configure(
        &mut self,
        channel: &str,
        snapshot: Snapshot,
        selected: &[String],
    ) -> Result<(), &'static str> {
        if self.conversations.len() >= MAX_CONVERSATIONS
            && !self.conversations.contains_key(channel)
        {
            return Err("Secure Messaging conversation limit reached");
        }
        if selected.is_empty()
            || selected.len() > pcem::MAX_RECIPIENTS
            || !selected
                .iter()
                .all(|id| snapshot.participant_user_ids.contains(id))
            || !selected.windows(2).all(|pair| pair[0] < pair[1])
        {
            return Err("Select at least one current participant");
        }
        let selected_recipients = selected
            .iter()
            .map(|id| Selected {
                user_id: id.clone(),
                fingerprint: self
                    .trusted_peers
                    .get(id)
                    .map(|p| p.identity.fingerprint.clone())
                    .unwrap_or_default(),
            })
            .collect();
        self.conversations.insert(
            channel.into(),
            Conversation {
                snapshot,
                enabled: true,
                review_required: None,
                selected_recipients,
                updated_at: pcem::now(),
                paused: false,
            },
        );
        Ok(())
    }

    /// Preview the next send. Only the sealing path commits this value to the vault.
    pub fn next_counter(&self) -> Result<u64, &'static str> {
        let floor = if self.shared_identity {
            pcem::now().saturating_mul(1000)
        } else {
            0
        };
        let counter = self.send_counter.saturating_add(1).max(floor);
        if counter > pcem::MAX_COUNTER {
            return Err("Secure Messaging counter exhausted");
        }
        Ok(counter)
    }

    pub fn replace_identity(
        &mut self,
        replacement: Identity,
        local: &str,
        time: u64,
    ) -> Result<(), pcem::Error> {
        let current = self.identity.public(local)?.fingerprint;
        let next = replacement.public(local)?.fingerprint;
        if current == next {
            return Ok(());
        }
        self.identity_history.remove(&next);
        let retired = std::mem::replace(&mut self.identity, replacement);
        self.identity_history.insert(
            current,
            HistoricalLocal {
                identity: retired,
                retired_at: time,
            },
        );
        trim_history(&mut self.identity_history, |entry| entry.retired_at);
        for conversation in self.conversations.values_mut().filter(|c| c.protected()) {
            conversation.review_required = Some(Review::LocalIdentityChanged);
        }
        Ok(())
    }

    pub fn observe_announcement(
        &mut self,
        identity: PublicIdentity,
        announced_at: u64,
        published_at: u64,
        time: u64,
    ) -> bool {
        let user = &identity.user_id;
        if self
            .peer_identity_history
            .get(user)
            .and_then(|history| history.get(&identity.fingerprint))
            .is_some_and(|old| published_at <= old.retired_at)
        {
            return false;
        }
        let mut changed = false;
        if let Some(peer) = self.trusted_peers.get_mut(user) {
            if published_at <= peer.known_since() {
                return false;
            }
            if peer.identity.fingerprint == identity.fingerprint {
                // The same key again changes nothing, and never takes back
                // a change. Posted after one, it may be its owner saying
                // which key is theirs: it can then be verified again.
                if !peer.key_changed || peer.key_changed_at.is_some_and(|at| published_at <= at) {
                    return false;
                }
            } else {
                let detected = peer.key_changed_at.unwrap_or(published_at);
                let earliest = Some(detected.min(published_at));
                changed = !peer.key_changed || peer.key_changed_at != earliest;
                peer.key_changed = true;
                peer.key_changed_at = earliest;
            }
        }
        if self.candidates.get(user).is_some_and(|candidate| published_at <= candidate.published_at) {
            return changed;
        }
        self.candidates.insert(
            user.clone(),
            Candidate {
                identity,
                announced_at,
                published_at,
                seen_at: time,
            },
        );
        if self.candidates.len() > MAX_PENDING
            && let Some(id) = self
                .candidates
                .iter()
                .min_by_key(|(_, candidate)| candidate.seen_at)
                .map(|(id, _)| id.clone())
        {
            self.candidates.remove(&id);
        }
        true
    }

    pub fn merge_import(&mut self, mut imported: State, local: &str) -> Result<(), &'static str> {
        let own = self
            .identity
            .public(local)
            .map_err(|_| "Invalid Phoenix identity")?
            .fingerprint;
        let theirs = imported
            .identity
            .public(local)
            .map_err(|_| "Invalid imported identity")?
            .fingerprint;
        // An explicit import chooses the old identity, but earlier Phoenix
        // keys remain available to read history. Where both clients decided
        // something, such as whose key is whose, the later decision holds.
        imported.shared_identity = true;
        imported.link_previews = self.link_previews;
        imported.notification_previews = self.notification_previews;
        imported.send_counter = imported.send_counter.max(self.send_counter);
        for (fingerprint, historical) in &self.identity_history {
            imported
                .identity_history
                .entry(fingerprint.clone())
                .or_insert_with(|| historical.clone());
        }
        if own != theirs {
            imported.identity_history.insert(
                own.clone(),
                HistoricalLocal {
                    identity: self.identity.clone(),
                    retired_at: pcem::now(),
                },
            );
        }
        imported.identity_history.remove(&theirs);
        while imported.identity_history.len() > MAX_HISTORY {
            trim_history(&mut imported.identity_history, |entry| entry.retired_at);
        }
        let now = pcem::now();
        let mut decided = BTreeSet::new();
        for (peer_id, peer) in &self.trusted_peers {
            match imported.trusted_peers.get_mut(peer_id) {
                None => {
                    imported.trusted_peers.insert(peer_id.clone(), peer.clone());
                }
                Some(found) if found.identity.fingerprint != peer.identity.fingerprint => {
                    // Both were verified: the key verified last is theirs,
                    // and the other reads what was sent with it.
                    decided.insert(peer_id.clone());
                    let earlier = if peer.trusted_at >= found.trusted_at {
                        std::mem::replace(found, peer.clone())
                    } else {
                        peer.clone()
                    };
                    let fingerprint = earlier.identity.fingerprint.clone();
                    let known = self.peer_identity_history.get(peer_id).and_then(|history| history.get(&fingerprint));
                    let history = imported
                        .peer_identity_history
                        .entry(peer_id.clone())
                        .or_default();
                    history.entry(fingerprint).or_insert_with(|| {
                        known.cloned().unwrap_or_else(|| HistoricalPeer {
                            announced_at: earlier.announced_at,
                            retired_at: earlier.key_changed_at.unwrap_or(now),
                            identity: earlier.identity,
                        })
                    });
                    trim_history(history, |entry| entry.retired_at);
                }
                Some(found) if peer.key_changed => {
                    found.key_changed = true;
                    found.key_changed_at = [found.key_changed_at, peer.key_changed_at]
                        .into_iter()
                        .flatten()
                        .min();
                }
                Some(_) => {}
            }
        }
        for (id, conversation) in &self.conversations {
            // One that either client encrypts stays encrypted.
            let holds = imported.conversations.get(id).is_none_or(|old| {
                (conversation.protected(), conversation.updated_at) > (old.protected(), old.updated_at)
            });
            if holds {
                let mut carried = conversation.clone();
                if own != theirs && carried.protected() {
                    carried.review_required = Some(Review::LocalIdentityChanged);
                }
                imported.conversations.insert(id.clone(), carried);
            }
        }
        for (id, history) in &self.peer_identity_history {
            let destination = imported
                .peer_identity_history
                .entry(id.clone())
                .or_default();
            for (fingerprint, historical) in history {
                destination
                    .entry(fingerprint.clone())
                    .or_insert_with(|| historical.clone());
            }
            while destination.len() > MAX_HISTORY {
                trim_history(destination, |entry| entry.retired_at);
            }
        }
        // No key is its owner's and a retired one at once.
        for (id, peer) in &imported.trusted_peers {
            if let Some(history) = imported.peer_identity_history.get_mut(id) {
                history.remove(&peer.identity.fingerprint);
            }
        }
        imported.peer_identity_history.retain(|_, history| !history.is_empty());
        for peer in &decided {
            imported.key_verified(peer);
        }
        // Keys that wait to be verified, unless this settled them.
        for candidate in self.candidates.values() {
            let Candidate { identity, announced_at, published_at, seen_at } = candidate.clone();
            imported.observe_announcement(identity, announced_at, published_at, seen_at);
        }
        for replay in self.replay_cache.iter() {
            if !imported.replay_cache.iter().any(|entry| {
                entry.discord_message_id == replay.discord_message_id
                    && entry.content_digest == replay.content_digest
            }) {
                imported.replay_cache.push_back(replay.clone());
            }
        }
        imported
            .replay_cache
            .make_contiguous()
            .sort_by_key(|entry| entry.seen_at);
        while imported.replay_cache.len() > MAX_REPLAY {
            imported.replay_cache.pop_front();
        }
        imported
            .validate(local)
            .map_err(|_| "The combined Secure Messaging state is invalid or exceeds its limits")?;
        imported.live_rows = self.live_rows.clone();
        *self = imported;
        Ok(())
    }

    /// What announced key `fingerprint`, posted by `user` at
    /// `published_at`, is to this account.
    pub fn key_status(&self, user: &str, fingerprint: &str, published_at: u64) -> KeyStatus {
        if self
            .peer_identity_history
            .get(user)
            .and_then(|history| history.get(fingerprint))
            .is_some_and(|old| published_at <= old.retired_at)
        {
            return KeyStatus::Older;
        }
        match self.trusted_peers.get(user) {
            Some(peer) if peer.identity.fingerprint == fingerprint && !peer.key_changed => KeyStatus::Verified,
            // Unless its owner posted it again after the other one.
            Some(peer)
                if peer.identity.fingerprint == fingerprint
                    && peer.key_changed_at.is_some_and(|at| published_at <= at) =>
            {
                KeyStatus::Suspended
            }
            Some(peer) if published_at <= peer.known_since() => KeyStatus::Older,
            Some(_) => KeyStatus::Changed,
            None => KeyStatus::Unverified,
        }
    }

    /// The key `peer` announced last that waits to be verified, however long
    /// ago: whoever verifies it compares all of its fingerprint.
    pub fn candidate(&self, peer: &str) -> Option<&Candidate> {
        self.candidates.get(peer)
    }

    pub fn verify(&mut self, user: &str, expected: &str) -> Result<(), &'static str> {
        if self
            .trusted_peers
            .get(user)
            .is_some_and(|peer| !peer.key_changed && peer.identity.fingerprint == expected)
        {
            return Ok(());
        }
        let candidate = self
            .candidate(user)
            .ok_or("Ask them to share their key again")?;
        if candidate.identity.fingerprint != expected {
            return Err("The peer fingerprint changed before verification");
        }
        if self.trusted_peers.len() >= MAX_PEERS && !self.trusted_peers.contains_key(user) {
            return Err("Secure Messaging peer limit reached");
        }
        let candidate = self
            .candidates
            .remove(user)
            .expect("candidate still present");
        let now = pcem::now();
        let new_peer = Peer {
            identity: candidate.identity,
            announced_at: candidate.announced_at,
            trusted_at: now,
            published_at: Some(candidate.published_at),
            key_changed: false,
            key_changed_at: None,
        };
        let next = new_peer.identity.fingerprint.clone();
        let previous = self.trusted_peers.insert(user.to_owned(), new_peer);
        if let Some(old) = previous {
            // The same key, verified again after another was announced,
            // retires nothing.
            if old.identity.fingerprint != next {
                if self.peer_identity_history.len() >= MAX_PEERS
                    && !self.peer_identity_history.contains_key(user)
                    && let Some(id) = self.peer_identity_history.keys().next().cloned()
                {
                    self.peer_identity_history.remove(&id);
                }
                let history = self
                    .peer_identity_history
                    .entry(user.to_owned())
                    .or_default();
                history.remove(&next);
                history.insert(
                    old.identity.fingerprint.clone(),
                    HistoricalPeer {
                        identity: old.identity,
                        announced_at: old.announced_at,
                        retired_at: old.key_changed_at.unwrap_or(candidate.published_at),
                    },
                );
                trim_history(history, |entry| entry.retired_at);
            }
            for c in self.conversations.values_mut().filter(|c| c.protected()) {
                if c.review_required != Some(Review::LocalIdentityChanged)
                    && c.selected_recipients.iter().any(|entry| entry.user_id == user)
                {
                    c.review_required = Some(Review::UnverifiedRecipients);
                }
            }
        } else {
            // Initial review satisfies an outstanding enable request. After
            // a replacement above, `key_verified` lets conversations go on.
            for c in self.conversations.values_mut() {
                for entry in &mut c.selected_recipients {
                    if entry.user_id == user && entry.fingerprint.is_empty() {
                        entry.fingerprint.clone_from(&next);
                    }
                }
            }
        }
        Ok(())
    }

    /// Who may have sent an envelope signed by the key `fingerprint`: this
    /// account or trusted peers, by their current or an earlier key.
    pub fn senders(&self, local: &str, fingerprint: &str) -> Vec<String> {
        let mut senders = Vec::new();
        if self.identity_history.contains_key(fingerprint)
            || self
                .identity
                .public(local)
                .is_ok_and(|own| own.fingerprint == fingerprint)
        {
            senders.push(local.to_owned());
        }
        for (id, peer) in &self.trusted_peers {
            if peer.identity.fingerprint == fingerprint
                || self
                    .peer_identity_history
                    .get(id)
                    .is_some_and(|history| history.contains_key(fingerprint))
            {
                senders.push(id.clone());
            }
        }
        senders
    }

    pub fn open_message(
        &self,
        local: &str,
        input: &Incoming<'_>,
        envelope: &Envelope,
    ) -> Result<String, pcem::Error> {
        let own = self.identity.public(local)?;
        let historical = self
            .identity_history
            .values()
            .filter(|entry| input.predates(envelope, entry.retired_at))
            .map(|entry| &entry.identity);
        if input.author == local {
            if envelope.fingerprint() == own.fingerprint {
                return envelope.decrypt(&self.identity, local, &own);
            }
            let key = self
                .identity_history
                .get(envelope.fingerprint())
                .filter(|entry| input.predates(envelope, entry.retired_at))
                .ok_or(pcem::Error::Authentication)?;
            return envelope.decrypt(&key.identity, local, &key.identity.public(local)?);
        }
        let peer = self.trusted_peers.get(input.author).ok_or(pcem::Error::Authentication)?;
        let sender = if envelope.fingerprint() == peer.identity.fingerprint {
            // While a new key waits to be verified, what was sent before it
            // was posted stays readable, as it is once the new key is.
            if peer.key_changed && !peer.key_changed_at.is_some_and(|at| input.predates(envelope, at)) {
                return Err(pcem::Error::Authentication);
            }
            &peer.identity
        } else {
            &self
                .peer_identity_history
                .get(input.author)
                .and_then(|history| history.get(envelope.fingerprint()))
                .filter(|entry| input.predates(envelope, entry.retired_at))
                .ok_or(pcem::Error::Authentication)?
                .identity
        };
        std::iter::once(&self.identity)
            .chain(historical)
            .find_map(|identity| envelope.decrypt(identity, local, sender).ok())
            .ok_or(pcem::Error::Authentication)
    }

    /// Whether `author` sealed `wire` to the key this account uses now.
    pub fn sealed_to_current_key(&self, local: &str, channel: &str, author: &str, wire: &str) -> bool {
        let Some(peer) = self.trusted_peers.get(author) else { return false };
        Envelope::parse(wire, channel, author).is_ok_and(|envelope| {
            envelope.decrypt(&self.identity, local, &peer.identity).map(zeroize::Zeroizing::new).is_ok()
        })
    }

    /// Why `wire`, which `author` posted in `channel`, did not open.
    pub fn closed(&self, local: &str, channel: &str, author: &str, wire: &str) -> Closed {
        let Ok(envelope) = Envelope::parse(wire, channel, author) else { return Closed::Damaged };
        let known = self.senders(local, envelope.fingerprint()).iter().any(|sender| sender == author);
        if author == local {
            return if known { Closed::Damaged } else { Closed::OwnOtherKey };
        }
        let Some(peer) = self.trusted_peers.get(author) else { return Closed::Unverified };
        if !known || peer.key_changed {
            return Closed::UnknownKey;
        }
        if !envelope.recipient_ids().any(|id| id == local) {
            return Closed::NotForYou;
        }
        Closed::OtherKeyOfYours
    }

    /// Editors consult the live window but cannot claim a new row until
    /// the projector or authenticated history actually observes it.
    pub fn live_conflict(&self, message: u64, envelope: &Envelope, wire: &str) -> bool {
        self.live_rows.lock().unwrap_or_else(PoisonError::into_inner)
            .known(message, envelope, wire) == Some(false)
    }

    pub fn claim_row(&self, message: u64, envelope: &Envelope, wire: &str) -> bool {
        self.live_rows.lock().unwrap_or_else(PoisonError::into_inner).claim(message, envelope, wire)
    }

    /// A row has a message ID but no edit timestamp. Use the verified edit
    /// time when available and reject known copies, counter reuse and old
    /// versions. Unseen messages and newer edits still need authentication.
    pub fn check_row(&self, input: &mut Incoming<'_>, envelope: &Envelope) -> bool {
        let mut latest = true;
        for entry in self.replay_cache.iter().rev() {
            let same_message = entry.discord_message_id == input.message;
            let same_key = entry.sender_fingerprint == envelope.fingerprint();
            if same_message && latest {
                if entry.channel_id != input.channel || entry.sender_user_id != input.author {
                    return false;
                }
                input.edited = input.edited.or(entry.edited_at);
                if same_key && entry.envelope_id == envelope.id() {
                    let digest = pcem::encode(Sha256::digest(input.content.as_bytes()));
                    return entry.matches(input, envelope, &digest);
                }
                latest = false;
            }
            if same_key && (entry.envelope_id == envelope.id()
                || entry.counter == envelope.counter()
                || (same_message && entry.counter > envelope.counter()))
            {
                return false;
            }
        }
        true
    }

    /// Whether `envelope` is the current version of its Discord record in
    /// the replay cache.
    #[cfg(test)]
    pub fn current_record(&self, input: &Incoming<'_>, envelope: &Envelope) -> bool {
        self.replay_cache
            .iter()
            .rev()
            .find(|e| e.discord_message_id == input.message)
            .is_some_and(|e| {
                e.matches(
                    input,
                    envelope,
                    &pcem::encode(Sha256::digest(input.content.as_bytes())),
                )
            })
    }

    /// Call after authenticating and before revealing. Exact re-fetches of
    /// the same Discord record are safe. Old edits remain in the cache as
    /// tombstones until the bounded replay window evicts them.
    pub fn record(
        &mut self,
        input: &Incoming<'_>,
        envelope: &Envelope,
    ) -> Result<bool, &'static str> {
        let digest = pcem::encode(Sha256::digest(input.content.as_bytes()));
        let same_id = self
            .replay_cache
            .iter()
            .filter(|entry| entry.discord_message_id == input.message);
        let current = same_id.clone().last();
        if current.is_some_and(|entry| entry.matches(input, envelope, &digest)) {
            return Ok(false);
        }
        if self.replay_cache.iter().any(|entry| {
            entry.sender_fingerprint == envelope.fingerprint()
                && (entry.envelope_id == envelope.id() || entry.counter == envelope.counter())
        }) || current.is_some_and(|entry| {
            entry.channel_id != input.channel
                || entry.sender_user_id != input.author
                || input.edited.is_none()
                || entry
                    .edited_at
                    .zip(input.edited)
                    .is_some_and(|(before, after)| before >= after)
        }) || same_id.into_iter().any(|entry| {
            entry.sender_fingerprint == envelope.fingerprint()
                && entry.counter >= envelope.counter()
        }) {
            return Err("Secure Messaging replay or edit rollback rejected");
        }
        if !self.claim_row(input.message.parse().map_err(|_| "Invalid Discord message ID")?, envelope, input.content) {
            return Err("Secure Messaging replay or edit rollback rejected");
        }
        self.replay_cache.push_back(Replay {
            channel_id: input.channel.into(),
            content_digest: digest,
            counter: envelope.counter(),
            discord_message_id: input.message.into(),
            envelope_id: envelope.id().into(),
            edited_at: input.edited,
            seen_at: pcem::now(),
            sender_fingerprint: envelope.fingerprint().into(),
            sender_user_id: input.author.into(),
        });
        if self.replay_cache.len() > MAX_REPLAY {
            self.replay_cache.pop_front();
        }
        Ok(true)
    }
}

fn trim_history<T>(history: &mut BTreeMap<String, T>, retirement: impl Fn(&T) -> u64) {
    if history.len() > MAX_HISTORY
        && let Some(id) = history
            .iter()
            .min_by_key(|(_, entry)| retirement(entry))
            .map(|(id, _)| id.clone())
    {
        history.remove(&id);
    }
}

#[cfg(test)]
mod key_status_tests {
    use super::*;

    const BOB: &str = "1250000000000000002";

    #[test]
    fn a_key_reads_as_what_the_account_made_of_it() {
        let mine = Identity::generate(1_700_000_000_000).unwrap();
        let mut state = State::new(mine);
        let bob = Identity::generate(1_700_000_000_000).unwrap().public(BOB).unwrap();
        let next = Identity::generate(1_700_000_000_000).unwrap().public(BOB).unwrap();
        let now = pcem::now();
        assert_eq!(state.key_status(BOB, &bob.fingerprint, now), KeyStatus::Unverified);
        state.observe_announcement(bob.clone(), now, now, now);
        state.verify(BOB, &bob.fingerprint).unwrap();
        assert_eq!(state.key_status(BOB, &bob.fingerprint, now), KeyStatus::Verified);
        assert_eq!(state.key_status(BOB, &next.fingerprint, now + 10), KeyStatus::Changed);
        assert_eq!(state.key_status(BOB, &next.fingerprint, now - 10), KeyStatus::Older, "posted before the trusted key");
        state.observe_announcement(next.clone(), now + 10, now + 10, now + 10);
        state.verify(BOB, &next.fingerprint).unwrap();
        assert_eq!(state.key_status(BOB, &bob.fingerprint, now), KeyStatus::Older, "replaced");
        assert_eq!(state.key_status(BOB, &next.fingerprint, now + 10), KeyStatus::Verified);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: &str = "1250000000000000001";
    const BOB: &str = "1250000000000000002";
    const CHANNEL: &str = "1250000000000000003";
    const ORIGINAL: &str = "1250000000000000004";
    const COPY: &str = "1250000000000000005";

    fn identity() -> Identity {
        Identity::generate(pcem::now()).unwrap()
    }

    #[test]
    fn link_previews_start_off_and_survive_a_vault_import() {
        let mut state = State::new(identity());
        assert!(!state.link_previews);
        // A vault written before the switch existed reads as off, and one
        // with it off does not name it.
        let saved = serde_json::to_value(&state).unwrap();
        assert!(saved.get("linkPreviews").is_none());
        state.link_previews = true;
        assert_eq!(serde_json::to_value(&state).unwrap()["linkPreviews"], true);
        state.merge_import(State::new(identity()), ALICE).unwrap();
        assert!(state.link_previews);
    }

    #[test]
    fn first_use_and_a_key_change_wait_for_the_key_to_be_verified() {
        let now = pcem::now();
        let mut state = State::new(identity());
        let snapshot = Snapshot {
            kind: Kind::Dm,
            participant_user_ids: vec![BOB.into()],
        };
        state
            .configure(CHANNEL, snapshot.clone(), &snapshot.participant_user_ids)
            .unwrap();
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::Unverified);
        state.validate(ALICE).unwrap();

        let bob = identity().public(BOB).unwrap();
        state.observe_announcement(bob.clone(), now, now, now);
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::Unverified);
        state.verify(BOB, &bob.fingerprint).unwrap();
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::On);
        assert!(!state.observe_announcement(bob.clone(), now, now + 200, now));

        let replacement = identity().public(BOB).unwrap();
        state.observe_announcement(replacement.clone(), now, now + 100, now);
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::NeedsReview);
        assert!(state.verify(BOB, &bob.fingerprint).is_err());
        state.verify(BOB, &replacement.fingerprint).unwrap();
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::Unverified);
        assert!(state.peer_identity_history[BOB].contains_key(&bob.fingerprint));
        state.key_verified(BOB);
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::On);
        assert!(!state.observe_announcement(bob, now, now, now));
        state.validate(ALICE).unwrap();
    }

    #[test]
    fn a_verified_key_announced_again_after_another_can_be_verified_again() {
        let now = pcem::now();
        let mut state = State::new(identity());
        let snapshot = Snapshot { kind: Kind::Dm, participant_user_ids: vec![BOB.into()] };
        state.configure(CHANNEL, snapshot.clone(), &snapshot.participant_user_ids).unwrap();
        let (first, other) = (identity().public(BOB).unwrap(), identity().public(BOB).unwrap());
        state.observe_announcement(first.clone(), now, now, now);
        state.verify(BOB, &first.fingerprint).unwrap();
        state.observe_announcement(other.clone(), now, now + 100, now);
        // An old post of the first key takes nothing back.
        assert!(!state.observe_announcement(first.clone(), now, now + 50, now));
        assert_eq!(state.key_status(BOB, &first.fingerprint, now), KeyStatus::Suspended);
        assert_eq!(state.candidate(BOB).unwrap().identity.fingerprint, other.fingerprint);
        // Nor does a new one by itself, but it can be verified again.
        assert_eq!(state.key_status(BOB, &first.fingerprint, now + 200), KeyStatus::Changed);
        assert!(state.observe_announcement(first.clone(), now, now + 200, now));
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::NeedsReview);
        state.verify(BOB, &first.fingerprint).unwrap();
        state.key_verified(BOB);
        assert_eq!(state.channel_status(CHANNEL), ChannelStatus::On);
        // All its cards are of the verified key again.
        assert_eq!(state.key_status(BOB, &first.fingerprint, now), KeyStatus::Verified);
        assert_eq!(state.key_status(BOB, &first.fingerprint, now + 200), KeyStatus::Verified);
        assert_eq!(state.key_status(BOB, &other.fingerprint, now + 100), KeyStatus::Older);
        assert!(!state.peer_identity_history.contains_key(BOB));
        state.validate(ALICE).unwrap();
    }

    #[test]
    fn an_import_keeps_the_later_decision_of_the_two_clients() {
        const CAROL: &str = "1250000000000000003";
        let now = pcem::now();
        let members = Snapshot { kind: Kind::GroupDm, participant_user_ids: vec![BOB.into(), CAROL.into()] };
        let trust = |state: &mut State, id: &str, at: u64| {
            let key = identity().public(id).unwrap();
            state.observe_announcement(key.clone(), at, at, now);
            state.verify(id, &key.fingerprint).unwrap();
            state.trusted_peers.get_mut(id).unwrap().trusted_at = at;
            key.fingerprint
        };
        let mut here = State::new(identity());
        let mut old = State::new(here.identity.clone());
        // Bob's key was verified here last, Carol's in the old client.
        let (bob, bob_before) = (trust(&mut here, BOB, now - 10), trust(&mut old, BOB, now - 90));
        let (carol_before, carol) = (trust(&mut here, CAROL, now - 80), trust(&mut old, CAROL, now - 20));
        // Here Carol was left out since.
        old.configure(CHANNEL, members.clone(), &members.participant_user_ids).unwrap();
        old.conversations.get_mut(CHANNEL).unwrap().updated_at = now - 60;
        here.configure(CHANNEL, members.clone(), &[BOB.to_owned()]).unwrap();
        // In a copy, a new key of Bob's waits to be verified.
        let mut waiting = here.clone();
        let newest = identity().public(BOB).unwrap();
        waiting.observe_announcement(newest.clone(), now, now, now);

        here.merge_import(old.clone(), ALICE).unwrap();
        assert_eq!(here.trusted_peers[BOB].identity.fingerprint, bob);
        assert_eq!(here.trusted_peers[CAROL].identity.fingerprint, carol);
        assert!(here.peer_identity_history[BOB].contains_key(&bob_before));
        assert!(here.peer_identity_history[CAROL].contains_key(&carol_before));
        let chosen: Vec<_> = here.conversations[CHANNEL].selected_recipients.iter().map(|to| to.user_id.as_str()).collect();
        assert_eq!(chosen, [BOB], "who was left out stays out");
        assert_eq!(here.channel_status(CHANNEL), ChannelStatus::On, "there is nothing left to ask");
        here.validate(ALICE).unwrap();

        waiting.merge_import(old, ALICE).unwrap();
        assert_eq!(waiting.channel_status(CHANNEL), ChannelStatus::NeedsReview);
        assert_eq!(waiting.candidate(BOB).unwrap().identity.fingerprint, newest.fingerprint);
        waiting.validate(ALICE).unwrap();
    }

    #[test]
    fn rejects_copies_reused_counters_and_edit_rollbacks() {
        let now = pcem::now();
        let bob = identity();
        let mut state = State::new(identity());
        let peer = state.identity.public(ALICE).unwrap();
        let sender = bob.public(BOB).unwrap();
        state.observe_announcement(sender, now, now, now);
        let fingerprint = state.candidate(BOB).unwrap().identity.fingerprint.clone();
        state.verify(BOB, &fingerprint).unwrap();

        let message = |text, counter| {
            pcem::encrypt(
                &bob,
                BOB,
                CHANNEL,
                std::slice::from_ref(&peer),
                text,
                &[],
                now,
                counter,
            )
            .unwrap()
        };
        let original = message("original", 1);
        let edit = message("edited", 2);
        let new_with_old_counter = message("different", 1);
        let incoming = |message, content, edited| Incoming {
            channel: CHANNEL,
            author: BOB,
            message,
            content,
            created: now,
            edited,
        };
        let mut accept = |input: Incoming<'_>| {
            let parsed = Envelope::parse(input.content, input.channel, input.author).unwrap();
            state.open_message(ALICE, &input, &parsed).unwrap();
            state.record(&input, &parsed)
        };
        assert_eq!(accept(incoming(ORIGINAL, &original, None)), Ok(true));
        assert_eq!(accept(incoming(ORIGINAL, &original, None)), Ok(false));
        assert!(accept(incoming(COPY, &original, None)).is_err());
        assert!(accept(incoming(COPY, &new_with_old_counter, None)).is_err());
        assert_eq!(accept(incoming(ORIGINAL, &edit, Some(now + 1))), Ok(true));
        assert!(accept(incoming(ORIGINAL, &original, Some(now + 2))).is_err());
        assert_eq!(accept(incoming(ORIGINAL, &edit, Some(now + 1))), Ok(false));
    }
}
