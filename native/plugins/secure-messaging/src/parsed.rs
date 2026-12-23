//! Envelopes as they were read. Opening one takes a signature check and a
//! key exchange, most of what a row costs, and the same envelope is opened
//! again whenever its row is: its files arrived, a key was verified, a page
//! of history is checked. What comes of it depends on the envelope's text,
//! where it was found, and the keys, and on nothing else, so it is
//! remembered by those. Whether the account should trust it is not: that is
//! `State`'s to say, each time.

use crate::replay::Mark;
use protonncord_pcem::{Envelope, Error, Identity, PublicIdentity};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    ops::Deref,
    sync::{Arc, Mutex, PoisonError},
};
use zeroize::Zeroizing;

/// The most envelopes remembered, and with them their plaintext, which the
/// host holds as well for the rows it draws. The oldest go first.
const MOST: usize = 1024;
/// The most pairs of keys one envelope is remembered to have been tried
/// with: an account's own few identities.
const MOST_KEYS: usize = 8;

/// What came of trying one pair of keys.
struct Attempt {
    local: String,
    /// The public half of the key it was tried with.
    key: String,
    sender: PublicIdentity,
    opened: Result<Zeroizing<String>, Error>,
}

/// An envelope found in a conversation, under an author.
pub struct Parsed {
    envelope: Envelope,
    /// SHA-256 of its text.
    pub digest: [u8; 32],
    pub mark: Mark,
    attempts: Mutex<Vec<Attempt>>,
}

impl Deref for Parsed {
    type Target = Envelope;
    fn deref(&self) -> &Envelope {
        &self.envelope
    }
}

impl Parsed {
    #[cfg(test)]
    pub fn parse(wire: &str, channel: &str, author: &str) -> Result<Self, Error> {
        Self::digested(wire, Sha256::digest(wire.as_bytes()).into(), channel, author)
    }

    fn digested(wire: &str, digest: [u8; 32], channel: &str, author: &str) -> Result<Self, Error> {
        let envelope = Envelope::parse(wire, channel, author)?;
        let mark = Mark::of(&envelope).ok_or(Error::Format)?;
        Ok(Self { envelope, digest, mark, attempts: Mutex::default() })
    }

    /// The plaintext, if `sender` signed the envelope and sealed it to
    /// `local`'s `identity`.
    pub fn decrypt(&self, identity: &Identity, local: &str, sender: &PublicIdentity) -> Result<Zeroizing<String>, Error> {
        let key = identity.encryption_key();
        let attempts = || self.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = attempts()
            .iter()
            .find(|attempt| attempt.key == key && attempt.sender == *sender && attempt.local == local)
        {
            return known.opened.clone();
        }
        let opened = self.envelope.decrypt(identity, local, sender).map(Zeroizing::new);
        let mut attempts = attempts();
        if attempts.len() < MOST_KEYS {
            attempts.push(Attempt { local: local.to_owned(), key: key.to_owned(), sender: sender.clone(), opened: opened.clone() });
        }
        opened
    }
}

/// An envelope's digest, and the conversation and author it was found under.
type Place = ([u8; 32], u64, u64);

#[derive(Default)]
struct Kept {
    parsed: HashMap<Place, Arc<Parsed>>,
    order: VecDeque<Place>,
}

/// The envelopes an account read last.
#[derive(Default)]
pub struct Memo(Mutex<Kept>);

impl Memo {
    pub fn parse(&self, wire: &str, channel: &str, author: &str) -> Result<Arc<Parsed>, Error> {
        let digest = Sha256::digest(wire.as_bytes()).into();
        let (Ok(channel_id), Ok(author_id)) = (channel.parse(), author.parse()) else {
            return Err(Error::Format);
        };
        let place = (digest, channel_id, author_id);
        let kept = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = kept().parsed.get(&place) {
            return Ok(known.clone());
        }
        let parsed = Arc::new(Parsed::digested(wire, digest, channel, author)?);
        let mut kept = kept();
        if let Some(known) = kept.parsed.get(&place) {
            // Another thread read it meanwhile.
            return Ok(known.clone());
        }
        kept.parsed.insert(place, parsed.clone());
        kept.order.push_back(place);
        if kept.order.len() > MOST
            && let Some(oldest) = kept.order.pop_front()
        {
            kept.parsed.remove(&oldest);
        }
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_pcem as pcem;

    const ALICE: &str = "1100000000000000001";
    const BOB: &str = "1100000000000000002";
    const CHANNEL: &str = "1200000000000000001";

    #[test]
    fn an_envelope_is_remembered_for_its_place_and_keys_only() {
        let now = pcem::now();
        let (alice, bob, other) = (
            Identity::generate(now).unwrap(),
            Identity::generate(now).unwrap(),
            Identity::generate(now).unwrap(),
        );
        let sender = bob.public(BOB).unwrap();
        let wire = pcem::encrypt(&bob, BOB, CHANNEL, &[alice.public(ALICE).unwrap()], "hi", &[], now, 1).unwrap();
        let memo = Memo::default();
        let read = memo.parse(&wire, CHANNEL, BOB).unwrap();
        for _ in 0..2 {
            assert_eq!(read.decrypt(&alice, ALICE, &sender).unwrap().as_str(), "hi");
            // Neither another key, another account nor another sender is
            // given what these were.
            assert!(read.decrypt(&other, ALICE, &sender).is_err());
            assert!(read.decrypt(&alice, BOB, &sender).is_err());
            assert!(read.decrypt(&alice, ALICE, &other.public(BOB).unwrap()).is_err());
            let mut forged = sender.clone();
            forged.signing_public_key = other.public(BOB).unwrap().signing_public_key;
            assert!(read.decrypt(&alice, ALICE, &forged).is_err());
        }
        assert!(Arc::ptr_eq(&read, &memo.parse(&wire, CHANNEL, BOB).unwrap()));
        // The same text elsewhere, or under someone else, is not the same
        // envelope.
        let elsewhere = memo.parse(&wire, "1200000000000000002", BOB).unwrap();
        assert!(elsewhere.decrypt(&alice, ALICE, &sender).is_err());
        assert!(memo.parse(&wire, CHANNEL, ALICE).unwrap().decrypt(&alice, ALICE, &sender).is_err());
        assert!(memo.parse("PCEM3:[]", CHANNEL, BOB).is_err());
    }

    #[test]
    fn only_so_many_are_remembered() {
        let now = pcem::now();
        let bob = Identity::generate(now).unwrap();
        let memo = Memo::default();
        for counter in 1..=MOST as u64 + 5 {
            let wire = pcem::encrypt(&bob, BOB, CHANNEL, &[], "hi", &[], now, counter).unwrap();
            memo.parse(&wire, CHANNEL, BOB).unwrap();
        }
        let kept = memo.0.lock().unwrap();
        assert_eq!((kept.parsed.len(), kept.order.len()), (MOST, MOST));
    }
}
