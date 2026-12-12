//! Conversation review in the composer. Protection stays on while sending is blocked.
use super::*;
use sha2::{Digest, Sha256};

impl ChannelMeta {
    pub(super) fn matches(&self, snapshot: &Snapshot) -> bool {
        self.group == (snapshot.kind == Kind::GroupDm)
            && self
                .participants
                .iter()
                .map(|p| &p.id)
                .eq(&snapshot.participant_user_ids)
    }
}

impl State {
    /// A manual pause requests the same explicit recipient review as a changed
    /// key. Older clients understand this persisted state and also block sends.
    pub(super) fn pause_for_review(&mut self, channel: &str) -> Result<()> {
        if self.channel_status(channel) != ChannelStatus::On {
            return Err("Only an active encrypted chat can be paused");
        }
        let chat = self.conversations.get_mut(channel).unwrap();
        chat.review_required = Some(Review::UnverifiedRecipients);
        chat.updated_at = pcem::now();
        Ok(())
    }

    /// Keep explicit exclusions. A new member is never selected by a roster refresh.
    pub(super) fn review_membership(&mut self, channel: &str, snapshot: Snapshot) -> bool {
        let Some(chat) = self.conversations.get_mut(channel) else {
            return false;
        };
        if !chat.protected() || chat.snapshot.kind != Kind::GroupDm || chat.snapshot == snapshot {
            return false;
        }
        chat.selected_recipients
            .retain(|r| snapshot.participant_user_ids.contains(&r.user_id));
        chat.snapshot = snapshot;
        chat.review_required = Some(Review::ParticipantChanged);
        chat.updated_at = pcem::now();
        true
    }

    pub(super) fn change_recipient(
        &mut self,
        channel: &str,
        snapshot: Snapshot,
        peer: &str,
        include: bool,
    ) -> Result<()> {
        let chat = self
            .conversations
            .get(channel)
            .ok_or("Open the lock to set up this group")?;
        if snapshot.kind != Kind::GroupDm || chat.snapshot != snapshot {
            return Err("Group members changed. Refresh the conversation first");
        }
        if include && !self.trusted_peers.get(peer).is_some_and(|p| !p.key_changed) {
            return Err("Verify this participant before selecting them");
        }
        let mut selected: BTreeSet<_> = chat.selected_recipients.iter().map(|r| r.user_id.clone()).collect();
        if include {
            selected.insert(peer.to_owned());
        } else {
            selected.remove(peer);
        }
        if selected.is_empty() {
            return Err("Select another recipient before removing the last one");
        }
        let enabled = chat.enabled;
        let review = chat.review_required.or_else(|| {
            (self.channel_status(channel) == ChannelStatus::NeedsReview).then_some(Review::UnverifiedRecipients)
        });
        let selected: Vec<_> = selected.into_iter().collect();
        self.configure(channel, snapshot, &selected)?;
        let chat = self.conversations.get_mut(channel).unwrap();
        chat.enabled = enabled;
        chat.review_required = review;
        Ok(())
    }

    pub(super) fn blocked_reason(&self, channel: &str) -> &'static str {
        let Some(chat) = self.conversations.get(channel).filter(|c| c.protected()) else {
            return "Protection is still active. Set up encryption for this chat";
        };
        if chat.selected_recipients.is_empty() {
            return "Select at least one current recipient";
        }
        for recipient in &chat.selected_recipients {
            let id = &recipient.user_id;
            match self.trusted_peers.get(id) {
                Some(peer) if peer.key_changed => {
                    return "A selected key changed. Compare fingerprints before verifying";
                }
                None if self.candidate(id).is_some() => return "Compare fingerprints, then verify the selected keys",
                None => return "Ask recipients without a key to share it in this chat",
                _ => {}
            }
        }
        match chat.review_required {
            Some(Review::ParticipantChanged) => "Group members changed. Check who will receive your messages",
            Some(Review::LocalIdentityChanged) => "Your key changed. Share it and review the recipients",
            _ => "Review the selected recipients and their verified keys",
        }
    }

    /// Bind Resume to the displayed account, membership, selection and verified keys.
    pub(super) fn resume_id(&self, user: u64, channel: &str) -> Option<String> {
        let chat = self.conversations.get(channel)?;
        if !chat.protected() || chat.selected_recipients.is_empty() || self.channel_status(channel) == ChannelStatus::On
        {
            return None;
        }
        let own = self.identity.public(&user.to_string()).ok()?;
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(user, channel, own.fingerprint, chat)).ok()?);
        for entry in &chat.selected_recipients {
            let peer = self.trusted_peers.get(&entry.user_id).filter(|p| !p.key_changed)?;
            hash.update(&peer.identity.fingerprint);
        }
        Some(format!("resume:{}", pcem::encode(hash.finalize())))
    }

    pub(super) fn resume(&mut self, user: u64, id: &str, snapshot: Snapshot, action: &str) -> Result<()> {
        if self.resume_id(user, id).as_deref() != Some(action) {
            return Err("This chat changed. Review the recipients again");
        }
        let chat = &self.conversations[id];
        if chat.snapshot != snapshot {
            return Err("Group members changed. Refresh the conversation first");
        }
        let selected: Vec<_> = chat.selected_recipients.iter().map(|r| r.user_id.clone()).collect();
        self.configure(id, snapshot, &selected)
    }
}

impl Shared {
    pub(super) fn pause_chat(&self, channel: u64) -> Result<String> {
        let user = self.user()?;
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.pause_for_review(&channel.to_string())?;
        account.save(next)?;
        Ok(String::new())
    }

    pub(super) fn resume_chat(&self, channel: u64, action: &str) -> Result<String> {
        let user = self.user()?;
        let snapshot = self.snapshot(user, channel)?;
        if self.user()? != user {
            return Err("The signed-in account changed");
        }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.resume(user, &channel.to_string(), snapshot, action)?;
        self.messaging
            .set_protected(user, channel, true)
            .map_err(|_| "Cannot protect this conversation")?;
        account.save(next)?;
        Ok(String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const USER: u64 = 1250000000000000001;
    const BOB: &str = "1250000000000000002";
    const CAROL: &str = "1250000000000000003";
    const DAN: &str = "1250000000000000004";
    const CHAT: &str = "1250000000000000005";

    fn group(ids: &[&str]) -> Snapshot {
        Snapshot {
            kind: Kind::GroupDm,
            participant_user_ids: ids.iter().map(|id| id.to_string()).collect(),
        }
    }
    fn identity() -> pcem::Identity {
        pcem::Identity::generate(pcem::now()).unwrap()
    }
    fn trust(state: &mut State, id: &str) {
        let now = pcem::now();
        let key = identity().public(id).unwrap();
        state.observe_announcement(key.clone(), now, now, now);
        state.verify(id, &key.fingerprint).unwrap();
    }

    #[test]
    fn changes_keep_exclusions_and_require_review_even_after_toggling() {
        let mut state = State::new(identity());
        for peer in [BOB, CAROL, DAN] {
            trust(&mut state, peer);
        }
        let original = group(&[BOB, CAROL]);
        let current = group(&[BOB, CAROL, DAN]);
        state.configure(CHAT, original.clone(), &[BOB.into()]).unwrap();
        assert!(state.review_membership(CHAT, current.clone()));
        assert!(!state.review_membership(CHAT, current.clone()));
        assert_eq!(state.selected(CHAT).unwrap().len(), 1);
        assert_eq!(state.selected(CHAT).unwrap()[0].user_id, BOB);
        let stale = state.resume_id(USER, CHAT).unwrap();
        assert!(stale.len() <= 64 && stale.bytes().all(|b| b.is_ascii_graphic()));
        assert!(state.resume(USER, CHAT, original.clone(), &stale).is_err());
        assert!(state.change_recipient(CHAT, original, CAROL, true).is_err());
        state.change_recipient(CHAT, current.clone(), DAN, true).unwrap();
        assert!(state.resume(USER, CHAT, current.clone(), &stale).is_err());
        let action = state.resume_id(USER, CHAT).unwrap();
        assert!(state.resume(USER + 1, CHAT, current.clone(), &action).is_err());
        assert_eq!(state.channel_status(CHAT), ChannelStatus::NeedsReview);
        state.resume(USER, CHAT, current.clone(), &action).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        assert!(state.resume(USER, CHAT, current, &action).is_err());
        state.validate(&USER.to_string()).unwrap();
    }

    #[test]
    fn last_selected_member_leaving_never_substitutes_another_recipient() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        trust(&mut state, CAROL);
        state.configure(CHAT, group(&[BOB, CAROL]), &[BOB.into()]).unwrap();
        let current = group(&[CAROL]);
        assert!(state.review_membership(CHAT, current.clone()));
        assert!(state.conversations[CHAT].protected());
        assert!(state.selected(CHAT).is_none());
        assert!(state.resume_id(USER, CHAT).is_none());
        state.validate(&USER.to_string()).unwrap();
        state.change_recipient(CHAT, current.clone(), CAROL, true).unwrap();
        assert!(state.change_recipient(CHAT, current.clone(), CAROL, false).is_err());
        assert_eq!(state.channel_status(CHAT), ChannelStatus::NeedsReview);
        let action = state.resume_id(USER, CHAT).unwrap();
        state.resume(USER, CHAT, current, &action).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
    }

    #[test]
    fn missing_keys_can_be_excluded_but_never_selected_without_verification() {
        let mut state = State::new(identity());
        let current = group(&[BOB, CAROL]);
        state
            .configure(CHAT, current.clone(), &[BOB.into(), CAROL.into()])
            .unwrap();
        trust(&mut state, BOB);
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Unverified);
        assert!(state.resume_id(USER, CHAT).is_none());
        state.change_recipient(CHAT, current.clone(), CAROL, false).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        assert!(state.change_recipient(CHAT, current.clone(), CAROL, true).is_err());
        state.conversations.get_mut(CHAT).unwrap().enabled = false;
        trust(&mut state, CAROL);
        state.change_recipient(CHAT, current, CAROL, true).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Off);
    }

    #[test]
    fn a_replacement_key_requires_a_new_review_even_after_verification() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        let current = group(&[BOB]);
        state.configure(CHAT, current.clone(), &[BOB.into()]).unwrap();
        state.conversations.get_mut(CHAT).unwrap().review_required = Some(Review::LocalIdentityChanged);
        let stale = state.resume_id(USER, CHAT).unwrap();
        let now = pcem::now();
        let key = identity().public(BOB).unwrap();
        state.observe_announcement(key.clone(), now, now + 100, now);
        assert!(state.resume_id(USER, CHAT).is_none());
        state.verify(BOB, &key.fingerprint).unwrap();
        assert!(state.resume(USER, CHAT, current.clone(), &stale).is_err());
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Unverified);
        let fresh = state.resume_id(USER, CHAT).unwrap();
        state.resume(USER, CHAT, current, &fresh).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
    }
}
