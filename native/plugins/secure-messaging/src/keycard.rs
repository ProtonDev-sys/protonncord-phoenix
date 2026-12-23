//! Key announcement rows, shown as cards: whose key it is, its fingerprint
//! and what it is to the account. The row of a key the account does not
//! trust has an item in its message menu that trusts it (`verify:…`, the
//! same UI event as the lock menu's Verify button), after the user has
//! compared the fingerprint with its owner outside Discord.

use crate::{
    Shared, pcem,
    state::{KeyStatus, State},
    verify_id, viewed_by,
};
use std::{collections::{BTreeMap, VecDeque}, sync::PoisonError};

/// The most announcement rows remembered for their menu items.
const MOST_ANNOUNCED: usize = 256;

/// When message `message` was posted, from its snowflake.
pub(crate) fn posted_at(message: u64) -> u64 {
    (message >> 22) + 1_420_070_400_000
}

struct Announced {
    /// The account it was drawn for: which keys are to be verified, and
    /// what became of trying, is each account's own.
    user: u64,
    channel: u64,
    message: u64,
    peer: String,
    /// The start of the fingerprint, as the item's ID carries it.
    tag: String,
    text: String,
    /// Why trusting it failed, shown on its row.
    note: Option<String>,
}

/// The announcement rows drawn lately whose keys may be trusted.
#[derive(Default)]
pub(crate) struct Announcements(VecDeque<Announced>);

impl Announcements {
    fn remember(&mut self, user: u64, channel: u64, message: u64, peer: &str, tag: &str, text: &str) {
        let same = |row: &&mut Announced| row.user == user && row.channel == channel && row.message == message;
        if let Some(known) = self.0.iter_mut().find(same) {
            if known.text != text {
                // An edited announcement: what failed before was another key.
                known.text = text.to_owned();
                known.tag = tag.to_owned();
                known.note = None;
            }
            return;
        }
        self.0.push_back(Announced {
            user,
            channel,
            message,
            peer: peer.to_owned(),
            tag: tag.to_owned(),
            text: text.to_owned(),
            note: None,
        });
        while self.0.len() > MOST_ANNOUNCED {
            self.0.pop_front();
        }
    }

    /// The newest row in `channel` announcing `peer`'s key that starts
    /// with `tag`, as drawn for `user`: its message and text.
    pub(crate) fn find(&self, user: u64, channel: u64, peer: &str, tag: &str) -> Option<(u64, String)> {
        self.row(user, channel, peer, tag).map(|row| (row.message, row.text.clone()))
    }

    fn row(&self, user: u64, channel: u64, peer: &str, tag: &str) -> Option<&Announced> {
        self.0
            .iter()
            .filter(|row| row.user == user && row.channel == channel && row.peer == peer && row.tag == tag)
            .max_by_key(|row| row.message)
    }

    /// The last key each person announced in `channel`, among the rows
    /// drawn for `user`: its owner, message and text.
    fn latest(&self, user: u64, channel: u64) -> Vec<(String, u64, String)> {
        let mut latest: BTreeMap<&str, &Announced> = BTreeMap::new();
        for row in self.0.iter().filter(|row| row.user == user && row.channel == channel) {
            let newest = latest.entry(&row.peer).or_insert(row);
            if row.message > newest.message {
                *newest = row;
            }
        }
        latest.into_iter().map(|(peer, row)| (peer.to_owned(), row.message, row.text.clone())).collect()
    }

    /// Notes on the row that announced the key why trusting it failed, or
    /// clears the note. The row's message, if there is one.
    pub(crate) fn note(&mut self, user: u64, channel: u64, peer: &str, tag: &str, note: Option<&str>) -> Option<u64> {
        let message = self.row(user, channel, peer, tag)?.message;
        let same = |row: &&mut Announced| row.user == user && row.channel == channel && row.message == message;
        let row = self.0.iter_mut().find(same)?;
        if row.note.as_deref() == note {
            return None;
        }
        row.note = note.map(str::to_owned);
        Some(message)
    }

    fn note_of(&self, user: u64, channel: u64, message: u64) -> Option<String> {
        self.0
            .iter()
            .find(|row| row.user == user && row.channel == channel && row.message == message)
            .and_then(|row| row.note.clone())
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

/// A key card: the row's text, the menu item it offers and the band it is
/// drawn in.
#[derive(Debug, PartialEq, Eq)]
struct Card {
    text: String,
    item: Option<&'static str>,
    tone: Option<&'static str>,
}

/// The card for a peer's key, shown as `fingerprint`, with what it is to
/// the account.
fn peer_card(status: KeyStatus, fingerprint: &str, note: Option<&str>) -> Card {
    const COMPARE: &str = "Compare it outside Discord first";
    let (title, hint, item, tone) = match status {
        KeyStatus::Verified => ("🔑 **Verified key**", None, None, Some("secure")),
        KeyStatus::Unverified => ("🔑 **Key to verify**", Some(COMPARE), Some("Verify key"), Some("warning")),
        KeyStatus::Changed => ("⚠️ **New key to verify**", Some(COMPARE), Some("Verify new key"), Some("danger")),
        KeyStatus::Suspended | KeyStatus::Older => ("🔑 **Old key**", None, None, None),
    };
    let mut text = format!("{title}\n`{fingerprint}`");
    if let Some(hint) = hint {
        text.push_str(&format!("\n*{hint}*"));
    }
    if let Some(note) = note.filter(|_| item.is_some()) {
        text.push_str(&format!("\n⚠️ {note}"));
    }
    Card { text, item, tone }
}

/// The card for an announcement that is not a valid key of its author.
const INVALID: &str = "⚠️ **Invalid key**";

fn card_json(card: &Card, id: Option<String>) -> String {
    let menu: Vec<serde_json::Value> = card
        .item
        .zip(id)
        .map(|(label, id)| serde_json::json!({ "id": id, "label": label }))
        .into_iter()
        .collect();
    serde_json::json!({
        "text": card.text,
        "row_only": true,
        "menu": menu,
        "tone": card.tone,
    })
    .to_string()
}

/// The card for a key the account announced itself: the one it uses now, or
/// another, which nobody should compare any more.
fn own_card(current: bool, fingerprint: &str) -> Card {
    let (title, tone) = if current { ("Your key", Some("secure")) } else { ("Your old key", None) };
    Card { text: format!("🔑 **{title}**\n`{fingerprint}`"), item: None, tone }
}

impl crate::Account {
    fn observe_replacement(&mut self, identity: &pcem::PublicIdentity, announced: u64, posted: u64) -> bool {
        let peer = &identity.user_id;
        if self.state.key_status(peer, &identity.fingerprint, posted) != KeyStatus::Changed {
            return false;
        }
        if self.state.trusted_peers[peer].key_changed
            && self.state.candidate(peer).is_some_and(|key| key.published_at >= posted)
            && self.state.trusted_peers[peer].key_changed_at.is_some_and(|first| first <= posted)
        {
            return false;
        }
        let mut next = self.state.clone();
        if !next.observe_announcement(identity.clone(), announced, posted, pcem::now()) {
            return false;
        }
        // It holds even if it cannot be written yet; the poll tries again.
        let _ = self.save_restrictions(next);
        true
    }
}

impl Shared {
    /// The card a key announcement's row shows to `user`. Every account sees
    /// its own: a key one of them trusts another may yet have to verify, and
    /// one's own key is a peer's to the other.
    pub(crate) fn project_announcement(
        &self,
        user: u64,
        channel: u64,
        message: u64,
        author_id: u64,
        text: &str,
    ) -> Option<String> {
        let author = author_id.to_string();
        let Ok((identity, announced_at)) = pcem::verify_announcement(text, &author) else {
            return Some(card_json(&Card { text: INVALID.to_owned(), item: None, tone: Some("danger") }, None));
        };
        let fingerprint = pcem::display_fingerprint(&identity.fingerprint).ok()?;
        let state = self.published_state(user)?;
        if author_id == user {
            let current = state.identity.public(&author).ok()?;
            let card = own_card(current.fingerprint == identity.fingerprint, &fingerprint);
            return Some(viewed_by(card_json(&card, None), user));
        }
        let posted = posted_at(message);
        let mut status = state.key_status(&author, &identity.fingerprint, posted);
        if status == KeyStatus::Changed {
            // Serialize a newly observed replacement with sealing. Never
            // show a changed card while still allowing the old key to send.
            let mut slot = self.lock();
            let account = self.open(&mut slot, user).ok()?;
            let changed = account.observe_replacement(&identity, announced_at, posted);
            status = account.state.key_status(&author, &identity.fingerprint, posted);
            drop(slot);
            if changed {
                let _ = self.messaging.invalidate_projections();
                self.publish_composer();
            }
        } else if status == KeyStatus::Unverified && state.waits_for_key(&channel.to_string(), &author) {
            // Sending waits for this very key: the lock says it is here.
            self.observe_announced_key(user, vec![(author.clone(), message, text.to_owned())]);
            self.publish_composer();
        }
        let id = verify_id(&author, &identity.fingerprint);
        let tag = id.rsplit(':').next().unwrap_or_default().to_owned();
        let mut announced = self.announced.lock().unwrap_or_else(PoisonError::into_inner);
        let note = if status == KeyStatus::Verified {
            None
        } else {
            announced.remember(user, channel, message, &author, &tag, text);
            announced.note_of(user, channel, message)
        };
        drop(announced);
        let card = peer_card(status, &fingerprint, note.as_deref());
        Some(viewed_by(card_json(&card, Some(id)), user))
    }

    /// Lets the keys on the cards drawn in `channel` be verified in its lock
    /// menu as it opens, however long ago they were posted: the menu's own
    /// look at the conversation is only at its latest messages.
    pub(crate) fn observe_announced(&self, user: u64, channel: u64) {
        let rows = self.announced.lock().unwrap_or_else(PoisonError::into_inner).latest(user, channel);
        self.observe_announced_key(user, rows);
    }

    /// Takes note of announcements, each its author, message and text.
    fn observe_announced_key(&self, user: u64, rows: Vec<(String, u64, String)>) {
        let mut slot = self.lock();
        let Ok(account) = self.open(&mut slot, user) else { return };
        let mut next = account.state.clone();
        let mut changed = false;
        for (peer, message, text) in rows {
            if let Ok((identity, announced_at)) = pcem::verify_announcement(&text, &peer) {
                changed |= next.observe_announcement(identity, announced_at, posted_at(message), pcem::now());
            }
        }
        if changed {
            let _ = account.save_restrictions(next);
        }
    }

    /// The open account's state as last saved, opening it first if needed.
    fn published_state(&self, user: u64) -> Option<std::sync::Arc<State>> {
        if let Some(state) = self.keys.get(user) {
            return Some(state);
        }
        let mut slot = self.lock();
        self.open(&mut slot, user).ok()?;
        drop(slot);
        self.keys.get(user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_key_in_use_is_shown_as_yours() {
        assert_eq!(own_card(true, "AA").tone, Some("secure"));
        let other = own_card(false, "AA");
        assert_eq!((other.tone, other.item), (None, None));
        assert!(other.text.contains("Your old key"));
    }

    #[test]
    fn replacement_blocks_sealing_before_the_next_history_poll() {
        use crate::{Account, ChannelStatus, Kind, Snapshot, Vault, vault, LegacyVaultStatus};
        let now = pcem::now();
        let user = "1250000000000000001";
        let peer = "1250000000000000002";
        let channel = "1250000000000000003";
        let temp = tempfile::tempdir().unwrap();
        let mut state = State::new(pcem::Identity::generate(now).unwrap());
        let old = pcem::Identity::generate(now).unwrap().public(peer).unwrap();
        state.observe_announcement(old.clone(), now, now, now);
        state.verify(peer, &old.fingerprint).unwrap();
        state.enable_chat(channel, Snapshot { kind: Kind::Dm, participant_user_ids: vec![peer.into()] }).unwrap();
        let vault = Vault::open(temp.path(), user, vault::Windows::Direct).unwrap().0;
        let mut account =
            Account::new(user.parse().unwrap(), vault, state, Default::default(), LegacyVaultStatus::NotFound);
        let wire = pcem::announce(&pcem::Identity::generate(now).unwrap(), peer).unwrap();
        let (new, created) = pcem::verify_announcement(&wire, peer).unwrap();
        assert!(!account.observe_replacement(&new, created, now - 1));
        assert_eq!(account.state.channel_status(channel), ChannelStatus::On);
        assert!(account.observe_replacement(&new, created, now + 1));
        assert!(!account.observe_replacement(&new, created, now + 1));
        assert_eq!(account.state.key_status(peer, &old.fingerprint, now), KeyStatus::Suspended);
        assert!(account.seal_text(channel, "offline").is_err());
        assert_eq!(account.state.send_counter, 0);
        drop(account);
        let (_, stored) = Vault::open(temp.path(), user, vault::Windows::Direct).unwrap();
        assert_eq!(stored.unwrap().channel_status(channel), ChannelStatus::NeedsReview);
    }

    #[test]
    fn only_a_key_not_trusted_offers_an_item() {
        assert_eq!(peer_card(KeyStatus::Verified, "AB", None).item, None);
        assert_eq!(peer_card(KeyStatus::Older, "AB", None).item, None);
        assert_eq!(peer_card(KeyStatus::Unverified, "AB", None).item, Some("Verify key"));
        assert_eq!(peer_card(KeyStatus::Changed, "AB", None).item, Some("Verify new key"));
        let json: serde_json::Value =
            serde_json::from_str(&card_json(&peer_card(KeyStatus::Unverified, "AB", None), Some("verify:1:x".into()))).unwrap();
        assert_eq!(json["menu"][0]["id"], "verify:1:x");
        assert_eq!(json["row_only"], true);
        let json: serde_json::Value =
            serde_json::from_str(&card_json(&peer_card(KeyStatus::Verified, "AB", None), Some("verify:1:x".into()))).unwrap();
        assert_eq!(json["menu"].as_array().map(Vec::len), Some(0));
        assert_eq!(json["tone"], "secure");
        assert_eq!(peer_card(KeyStatus::Changed, "AB", None).tone, Some("danger"));
        assert_eq!(peer_card(KeyStatus::Unverified, "AB", None).tone, Some("warning"));
    }

    #[test]
    fn a_failed_trust_is_noted_on_the_row_that_announced_it() {
        let mut rows = Announcements::default();
        rows.remember(1, 5, 100, "2", "tag", "PCEK1:a");
        rows.remember(1, 5, 200, "2", "tag", "PCEK1:a");
        assert_eq!(rows.find(1, 5, "2", "tag"), Some((200, "PCEK1:a".to_owned())), "the newest row");
        assert_eq!(rows.latest(1, 5), [("2".to_owned(), 200, "PCEK1:a".to_owned())]);
        assert!(rows.latest(1, 6).is_empty());
        assert_eq!(rows.note(1, 5, "2", "tag", Some("no")), Some(200));
        assert_eq!(rows.note(1, 5, "2", "tag", Some("no")), None, "already shown");
        assert_eq!(rows.note_of(1, 5, 200).as_deref(), Some("no"));
        assert!(peer_card(KeyStatus::Unverified, "AB", Some("no")).text.ends_with("⚠️ no"));
        rows.remember(1, 5, 200, "2", "other", "PCEK1:b");
        assert_eq!(rows.note_of(1, 5, 200), None, "an edit clears it");
        assert_eq!(rows.find(1, 6, "2", "tag"), None, "another channel");
    }

    #[test]
    fn two_accounts_in_one_conversation_keep_their_own_announcements() {
        let mut rows = Announcements::default();
        // Accounts 1 and 2 are both there: each has the other's key to
        // verify, and 3's.
        rows.remember(1, 5, 100, "3", "tag", "PCEK1:c");
        rows.remember(2, 5, 100, "3", "tag", "PCEK1:c");
        rows.remember(2, 5, 200, "1", "one", "PCEK1:a");
        assert_eq!(rows.note(1, 5, "3", "tag", Some("no")), Some(100));
        assert_eq!(rows.note_of(2, 5, 100), None, "what failed for one account is not said to the other");
        assert_eq!(rows.find(1, 5, "1", "one"), None, "no account verifies its own key");
        assert_eq!(rows.latest(1, 5).len(), 1);
        assert_eq!(rows.latest(2, 5).len(), 2);
    }

    #[test]
    fn a_card_says_whose_view_it_is() {
        let view = |card: &Card, user| -> serde_json::Value {
            serde_json::from_str(&viewed_by(card_json(card, None), user)).unwrap()
        };
        // The same announcement, to the account that posted it and to the
        // other one signed in here.
        let (own, peer) = (view(&own_card(true, "AB"), 1), view(&peer_card(KeyStatus::Unverified, "AB", None), 2));
        assert_eq!((own["account"].as_str(), peer["account"].as_str()), (Some("1"), Some("2")));
        assert_ne!(own["text"], peer["text"]);
        assert_eq!(own["row_only"], true);
    }

    #[test]
    fn a_snowflake_tells_when_it_was_posted() {
        assert_eq!(posted_at(0), 1_420_070_400_000);
        assert_eq!(posted_at(175_928_847_299_117_063), 1_462_015_105_796);
    }
}
