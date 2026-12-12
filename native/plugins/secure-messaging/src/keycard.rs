//! Key announcement rows, shown as cards: whose key it is, its fingerprint
//! and what it is to the account. The row of a key the account does not
//! trust has an item in its message menu that trusts it (`verify:…`, the
//! same UI event as the lock menu's Verify button), after the user has
//! compared the fingerprint with its owner outside Discord.

use crate::{
    Shared, pcem,
    state::{KeyStatus, State},
    verify_id,
};
use std::{collections::VecDeque, sync::PoisonError};

/// The most announcement rows remembered for their menu items.
const MOST_ANNOUNCED: usize = 256;

/// When message `message` was posted, from its snowflake.
pub(crate) fn posted_at(message: u64) -> u64 {
    (message >> 22) + 1_420_070_400_000
}

struct Announced {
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
    fn remember(&mut self, channel: u64, message: u64, peer: &str, tag: &str, text: &str) {
        if let Some(known) = self.0.iter_mut().find(|row| row.channel == channel && row.message == message) {
            if known.text != text {
                // An edited announcement: what failed before was another key.
                known.text = text.to_owned();
                known.tag = tag.to_owned();
                known.note = None;
            }
            return;
        }
        self.0.push_back(Announced {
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
    /// with `tag`: its message and text.
    pub(crate) fn find(&self, channel: u64, peer: &str, tag: &str) -> Option<(u64, String)> {
        self.row(channel, peer, tag).map(|row| (row.message, row.text.clone()))
    }

    fn row(&self, channel: u64, peer: &str, tag: &str) -> Option<&Announced> {
        self.0
            .iter()
            .filter(|row| row.channel == channel && row.peer == peer && row.tag == tag)
            .max_by_key(|row| row.message)
    }

    /// Notes on the row that announced the key why trusting it failed, or
    /// clears the note. The row's message, if there is one.
    pub(crate) fn note(&mut self, channel: u64, peer: &str, tag: &str, note: Option<&str>) -> Option<u64> {
        let message = self.row(channel, peer, tag)?.message;
        let row = self.0.iter_mut().find(|row| row.channel == channel && row.message == message)?;
        if row.note.as_deref() == note {
            return None;
        }
        row.note = note.map(str::to_owned);
        Some(message)
    }

    fn note_of(&self, channel: u64, message: u64) -> Option<String> {
        self.0
            .iter()
            .find(|row| row.channel == channel && row.message == message)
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
    let (title, hint, item, tone) = match status {
        KeyStatus::Verified => ("🔑 **Verified Secure Messaging key**", None, None, Some("secure")),
        KeyStatus::Unverified => (
            "🔑 **Encryption key needs verification**",
            Some("Compare this fingerprint with them outside Discord, then choose **Trust key** in the message's menu."),
            Some("Trust key"),
            Some("warning"),
        ),
        KeyStatus::Changed => (
            "⚠️ **Encryption key changed**",
            Some(
                "This can be a reset or someone pretending to be them. Check it with them outside Discord before you choose **Replace verified key** in the message's menu.",
            ),
            Some("Replace verified key"),
            Some("danger"),
        ),
        KeyStatus::Older => (
            "🔑 **Older Secure Messaging key announcement ignored**",
            Some("A newer key is verified for this person. This one cannot replace it."),
            None,
            None,
        ),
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
const INVALID: &str = "⚠️ **Invalid Secure Messaging key announcement**\n*It is not signed by the person who posted it, so it is ignored.*";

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

impl Shared {
    /// The card a key announcement's row shows.
    pub(crate) fn project_announcement(&self, channel: u64, message: u64, author_id: u64, text: &str) -> Option<String> {
        let user = self.user().ok()?;
        let author = author_id.to_string();
        let Ok((identity, _)) = pcem::verify_announcement(text, &author) else {
            return Some(card_json(&Card { text: INVALID.to_owned(), item: None, tone: Some("danger") }, None));
        };
        let fingerprint = pcem::display_fingerprint(&identity.fingerprint).ok()?;
        if author_id == user {
            let card = Card {
                text: format!(
                    "🔑 **Your Secure Messaging key**\n`{fingerprint}`\n*Others compare this fingerprint with you outside Discord.*"
                ),
                item: None,
                tone: Some("secure"),
            };
            return Some(card_json(&card, None));
        }
        let state = self.published_state(user)?;
        let status = state.key_status(&author, &identity.fingerprint, posted_at(message));
        let id = verify_id(&author, &identity.fingerprint);
        let tag = id.rsplit(':').next().unwrap_or_default().to_owned();
        let mut announced = self.announced.lock().unwrap_or_else(PoisonError::into_inner);
        let note = if status == KeyStatus::Verified {
            None
        } else {
            announced.remember(channel, message, &author, &tag, text);
            announced.note_of(channel, message)
        };
        drop(announced);
        let card = peer_card(status, &fingerprint, note.as_deref());
        Some(card_json(&card, Some(id)))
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
    fn only_a_key_not_trusted_offers_an_item() {
        assert_eq!(peer_card(KeyStatus::Verified, "AB", None).item, None);
        assert_eq!(peer_card(KeyStatus::Older, "AB", None).item, None);
        assert_eq!(peer_card(KeyStatus::Unverified, "AB", None).item, Some("Trust key"));
        assert_eq!(peer_card(KeyStatus::Changed, "AB", None).item, Some("Replace verified key"));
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
        rows.remember(5, 100, "2", "tag", "PCEK1:a");
        rows.remember(5, 200, "2", "tag", "PCEK1:a");
        assert_eq!(rows.find(5, "2", "tag"), Some((200, "PCEK1:a".to_owned())), "the newest row");
        assert_eq!(rows.note(5, "2", "tag", Some("no")), Some(200));
        assert_eq!(rows.note(5, "2", "tag", Some("no")), None, "already shown");
        assert_eq!(rows.note_of(5, 200).as_deref(), Some("no"));
        assert!(peer_card(KeyStatus::Unverified, "AB", Some("no")).text.ends_with("⚠️ no"));
        rows.remember(5, 200, "2", "other", "PCEK1:b");
        assert_eq!(rows.note_of(5, 200), None, "an edit clears it");
        assert_eq!(rows.find(6, "2", "tag"), None, "another channel");
    }

    #[test]
    fn a_snowflake_tells_when_it_was_posted() {
        assert_eq!(posted_at(0), 1_420_070_400_000);
        assert_eq!(posted_at(175_928_847_299_117_063), 1_462_015_105_796);
    }
}
