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

impl state::Conversation {
    fn review_group(&mut self, snapshot: Snapshot) {
        self.selected_recipients.retain(|r| snapshot.participant_user_ids.contains(&r.user_id));
        self.snapshot = snapshot;
        self.review_required = Some(Review::ParticipantChanged);
        self.updated_at = pcem::now();
    }
}

impl State {
    /// Use the members shown in the lock menu for a group that is off.
    /// Its saved snapshot still records who the last selection was for.
    pub(super) fn history_participants(&self, channel: &str, meta: Option<&ChannelMeta>) -> Option<Vec<String>> {
        let chat = self.conversations.get(channel);
        if let Some(meta) = meta
            && chat.is_none_or(|c| !c.protected() && c.snapshot.kind == Kind::GroupDm && meta.group)
        {
            return Some(meta.participants.iter().map(|p| p.id.clone()).collect());
        }
        chat.map(|c| c.snapshot.participant_user_ids.clone())
    }

    /// Only a group's first setup chooses defaults. Re-enabling a group
    /// after a roster change follows the same review as an active chat.
    pub(super) fn enable_chat(&mut self, channel: &str, snapshot: Snapshot) -> Result<()> {
        if let Some(chat) = self.conversations.get_mut(channel) {
            if chat.protected() {
                return Err("Encryption is already requested. Review the lock menu to resume sending");
            }
            if chat.snapshot.kind == Kind::GroupDm
                && snapshot.kind == Kind::GroupDm
                && (chat.snapshot != snapshot || chat.selected_recipients.is_empty())
            {
                chat.enabled = true;
                chat.review_group(snapshot);
                return Ok(());
            }
            if chat.snapshot == snapshot && !chat.selected_recipients.is_empty() {
                let selected: Vec<_> = chat.selected_recipients.iter().map(|r| r.user_id.clone()).collect();
                return self.configure(channel, snapshot, &selected);
            }
        }
        let mut selected = snapshot.participant_user_ids.clone();
        if snapshot.kind == Kind::GroupDm {
            let verified: Vec<_> = selected
                .iter()
                .filter(|id| self.trusted_peers.get(*id).is_some_and(|p| !p.key_changed))
                .cloned()
                .collect();
            if !verified.is_empty() {
                selected = verified;
            }
        }
        self.configure(channel, snapshot, &selected)
    }

    /// Blocks sends until Resume and keeps protection. The review it also
    /// sets blocks them in Phoenix builds that do not know `paused`.
    pub(super) fn pause(&mut self, channel: &str) -> Result<()> {
        if self.channel_status(channel) != ChannelStatus::On {
            return Err("Only an active encrypted chat can be paused");
        }
        let chat = self.conversations.get_mut(channel).expect("an active chat is configured");
        chat.paused = true;
        chat.review_required = Some(Review::UnverifiedRecipients);
        chat.updated_at = pcem::now();
        Ok(())
    }

    /// A protected group's members changed: those who left are dropped from
    /// the selection, newcomers are never added, and sending waits for review.
    pub(super) fn review_membership(&mut self, channel: &str, snapshot: Snapshot) -> bool {
        let Some(chat) = self.conversations.get_mut(channel) else {
            return false;
        };
        if !chat.protected() || chat.snapshot.kind != Kind::GroupDm || chat.snapshot == snapshot {
            return false;
        }
        chat.review_group(snapshot);
        true
    }

    /// Includes or leaves out `peer` in a group, against its live members
    /// `snapshot`: chosen recipients still there stay chosen. Only Resume
    /// lets a blocked chat send again, whoever is left out.
    pub(super) fn change_recipient(
        &mut self,
        channel: &str,
        snapshot: Snapshot,
        peer: &str,
        include: bool,
    ) -> Result<()> {
        if snapshot.kind != Kind::GroupDm {
            return Err("Recipients are chosen in group DMs only");
        }
        if include && !self.trusted_peers.get(peer).is_some_and(|p| !p.key_changed) {
            return Err("Verify this participant before selecting them");
        }
        // A protected chat whose members changed is reviewed as a send would.
        self.review_membership(channel, snapshot.clone());
        let status = self.channel_status(channel);
        let chat = self
            .conversations
            .get(channel)
            .ok_or("Open the lock to set up this group")?;
        let mut selected: BTreeSet<_> = chat
            .selected_recipients
            .iter()
            .filter(|r| snapshot.participant_user_ids.contains(&r.user_id))
            .map(|r| r.user_id.clone())
            .collect();
        if include {
            selected.insert(peer.to_owned());
        } else {
            selected.remove(peer);
        }
        if selected.is_empty() {
            return Err("Select another recipient before removing the last one");
        }
        let (enabled, paused) = (chat.enabled, chat.paused);
        let review = chat.review_required.or_else(|| {
            matches!(status, ChannelStatus::NeedsReview | ChannelStatus::Unverified)
                .then_some(Review::UnverifiedRecipients)
        });
        let selected: Vec<_> = selected.into_iter().collect();
        self.configure(channel, snapshot, &selected)?;
        let chat = self.conversations.get_mut(channel).expect("configured above");
        chat.enabled = enabled;
        chat.review_required = review;
        chat.paused = paused;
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
            _ if chat.paused => "Sending is paused. Resume it from the lock",
            _ => "Review the selected recipients and their verified keys",
        }
    }

    /// Why sending waits for Resume, in a few words.
    pub(super) fn resume_tag(&self, channel: &str) -> &'static str {
        let replaced = |chat: &crate::state::Conversation| {
            chat.selected_recipients.iter().any(|entry| {
                self.trusted_peers
                    .get(&entry.user_id)
                    .is_some_and(|peer| peer.identity.fingerprint != entry.fingerprint)
            })
        };
        match self.conversations.get(channel) {
            Some(chat) if matches!(chat.review_required, Some(Review::ParticipantChanged)) => "Members changed",
            Some(chat) if matches!(chat.review_required, Some(Review::LocalIdentityChanged)) => "Your key changed",
            Some(chat) if replaced(chat) => "Keys changed",
            Some(chat) if chat.paused => "Paused",
            _ => "Recipients changed",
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
            return Err("Group members changed. Review the recipients again");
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
        next.pause(&channel.to_string())?;
        account.save(next)?;
        Ok(String::new())
    }

    pub(super) fn resume_chat(&self, channel: u64, action: &str) -> Result<String> {
        let user = self.user()?;
        let snapshot = self.snapshot(user, channel)?;
        if self.user()? != user {
            return Err("The signed-in account changed");
        }
        let id = channel.to_string();
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        // Members that changed since the menu was drawn are reviewed as a
        // send would review them, not resumed.
        if next.review_membership(&id, snapshot.clone()) {
            account.save(next)?;
            drop(slot);
            return self.members_checked(user, channel, Err(MEMBERS_CHANGED));
        }
        next.resume(user, &id, snapshot, action)?;
        self.messaging
            .set_protected(user, channel, true)
            .map_err(|_| "Cannot protect this conversation")?;
        account.save(next)?;
        Ok(String::new())
    }

    /// A send or Resume that found the group's members changed has saved
    /// the review; the open menu then lists the members as they are now.
    pub(super) fn members_checked<T>(&self, user: u64, channel: u64, result: Result<T>) -> Result<T> {
        if matches!(result, Err(MEMBERS_CHANGED)) {
            let _ = self.refresh_channel_meta(user, channel);
        }
        result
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

    fn menu(state: &State, ids: &[&str], page: usize) -> Vec<OwnedItem> {
        let meta = ChannelMeta {
            name: None,
            group: true,
            participants: ids.iter().map(|&id| Participant { id: id.into(), name: id.into() }).collect(),
        };
        Shared::composer_rows(Some((USER, state)), CHAT, Some(&meta), state.channel_status(CHAT), String::new(), page)
    }

    #[test]
    fn leave_out_stays_with_each_selected_members_verify_button_across_pages() {
        const EVE: &str = "1250000000000000006";
        const FRAN: &str = "1250000000000000007";
        let ids = [BOB, CAROL, DAN, EVE, FRAN];
        let mut state = State::new(identity());
        for id in ids {
            trust(&mut state, id);
        }
        state.configure(CHAT, group(&ids), &[BOB.into(), CAROL.into(), FRAN.into()]).unwrap();
        let now = pcem::now();
        for id in ids {
            state.observe_announcement(identity().public(id).unwrap(), now, now + 100, now);
        }
        for (page, expected) in [(0, vec![BOB, CAROL]), (1, vec![FRAN])] {
            let rows = menu(&state, &ids, page);
            let mut offered = Vec::new();
            for (index, row) in rows.iter().enumerate() {
                if let OwnedItem::Button { id, .. } = row && let Some(peer) = id.strip_prefix("leave:") {
                    assert!(matches!(&rows[index - 1], OwnedItem::Button { id, .. }
                        if verify_target(id).is_some_and(|(user, _)| user == peer)));
                    offered.push(peer);
                }
            }
            assert_eq!(offered, expected);
            assert!(rows.iter().any(|r| matches!(r, OwnedItem::Section { title }
                if title == "Recipients · 3 of 5 selected")));
        }
    }

    #[test]
    fn the_only_recipient_cannot_be_left_out_until_someone_else_is_chosen() {
        let mut state = State::new(identity());
        let ids = [BOB, CAROL];
        trust(&mut state, BOB);
        trust(&mut state, CAROL);
        state.configure(CHAT, group(&ids), &[BOB.into()]).unwrap();
        // One row for Bob: tagged while verified, Verify alone with a new key.
        let only = |state: &State, verified: bool| {
            let rows = menu(state, &ids, 0);
            assert_eq!(
                rows.iter().any(|r| matches!(r, OwnedItem::Text { title, subtitle }
                    if *title == format!("{BOB} · only recipient") && !subtitle.is_empty())),
                verified
            );
            assert_eq!(
                rows.iter().any(|r| matches!(r, OwnedItem::Button { id, .. }
                    if verify_target(id).is_some_and(|(user, _)| user == BOB))),
                !verified
            );
            assert_eq!(rows.iter().filter(|r| match r {
                OwnedItem::Text { title, .. } | OwnedItem::Button { title, .. } | OwnedItem::Switch { title, .. } => {
                    title.starts_with(BOB)
                }
                OwnedItem::Section { .. } => false,
            }).count(), 1);
            assert!(!rows.iter().any(|r| matches!(r, OwnedItem::Button { id, .. } if id.starts_with("leave:"))));
            assert!(!rows.iter().any(|r| matches!(r, OwnedItem::Switch { id, .. } if id == &format!("recipient:{BOB}"))));
            assert!(rows.iter().any(|r| matches!(r, OwnedItem::Switch { id, checked: false, .. }
                if id == &format!("recipient:{CAROL}"))));
        };
        only(&state, true);
        let now = pcem::now();
        state.observe_announcement(identity().public(BOB).unwrap(), now, now + 100, now);
        only(&state, false);
        state.change_recipient(CHAT, group(&ids), CAROL, true).unwrap();
        assert!(menu(&state, &ids, 0).iter().any(|r| matches!(r, OwnedItem::Button { id, .. }
            if id == &format!("leave:{BOB}"))));
        state.change_recipient(CHAT, group(&ids), BOB, false).unwrap();
        assert_ne!(state.channel_status(CHAT), ChannelStatus::On);
        let rows = menu(&state, &ids, 0);
        assert!(rows.iter().any(|r| matches!(r, OwnedItem::Switch { id, subtitle, checked: true, .. }
            if id == "encrypt" && subtitle == "Review recipients, then resume")));
        assert!(rows.iter().any(|r| matches!(r, OwnedItem::Button { id, .. } if id.starts_with("resume:"))));
    }

    #[test]
    fn a_paused_group_needs_the_current_members_before_offering_resume() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        state.configure(CHAT, group(&[BOB, CAROL]), &[BOB.into()]).unwrap();
        state.pause(CHAT).unwrap();
        let stale = menu(&state, &[BOB, DAN], 0);
        assert!(stale.iter().any(|r| matches!(r, OwnedItem::Text { title, .. } if title == "Checking members…")));
        assert!(!stale.iter().any(|r| matches!(r, OwnedItem::Button { id, .. } if id.starts_with("resume:"))));
        let current = menu(&state, &[BOB, CAROL], 0);
        assert!(current.iter().any(|r| matches!(r, OwnedItem::Switch { id, subtitle, checked: true, .. }
            if id == "encrypt" && subtitle == "Paused")));
        assert!(current.iter().any(|r| matches!(r, OwnedItem::Button { id, .. } if id.starts_with("resume:"))));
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
        assert!(state.resume(USER, CHAT, original, &stale).is_err());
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
    fn members_without_keys_are_left_out_by_switch_and_only_resume_sends() {
        let mut state = State::new(identity());
        let current = group(&[BOB, CAROL]);
        state
            .configure(CHAT, current.clone(), &[BOB.into(), CAROL.into()])
            .unwrap();
        trust(&mut state, BOB);
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Unverified);
        assert!(state.resume_id(USER, CHAT).is_none());
        state.change_recipient(CHAT, current.clone(), CAROL, false).unwrap();
        // Leaving Carol out does not resume sending by itself.
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Unverified);
        assert_eq!(state.resume_tag(CHAT), "Recipients changed");
        let action = state.resume_id(USER, CHAT).unwrap();
        state.resume(USER, CHAT, current.clone(), &action).unwrap();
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

    #[test]
    fn first_setup_without_verified_keys_waits_for_the_dm_or_group_recipients() {
        for snapshot in [
            Snapshot { kind: Kind::Dm, participant_user_ids: vec![BOB.into()] },
            group(&[BOB, CAROL]),
        ] {
            let mut state = State::new(identity());
            state.enable_chat(CHAT, snapshot.clone()).unwrap();
            assert_eq!(state.channel_status(CHAT), ChannelStatus::Unverified);
            assert!(state.resume_id(USER, CHAT).is_none());
            let chat = &state.conversations[CHAT];
            assert!(chat.protected());
            let selected: Vec<_> = chat.selected_recipients.iter().map(|r| r.user_id.clone()).collect();
            assert_eq!(selected, snapshot.participant_user_ids);
        }
    }

    #[test]
    fn re_enabling_keeps_exclusions_and_waits_for_review_after_a_join() {
        let mut state = State::new(identity());
        for id in [BOB, CAROL, DAN] {
            trust(&mut state, id);
        }
        let old = group(&[BOB, CAROL]);
        state.configure(CHAT, old.clone(), &[BOB.into()]).unwrap();
        state.conversations.get_mut(CHAT).unwrap().enabled = false;
        state.enable_chat(CHAT, old).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        assert_eq!(state.selected(CHAT).unwrap().len(), 1);
        state.conversations.get_mut(CHAT).unwrap().enabled = false;
        let now = group(&[BOB, CAROL, DAN]);
        state.enable_chat(CHAT, now.clone()).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::NeedsReview);
        assert!(state.enable_chat(CHAT, now.clone()).is_err());
        assert_eq!(state.resume_tag(CHAT), "Members changed");
        let action = state.resume_id(USER, CHAT).unwrap();
        state.resume(USER, CHAT, now, &action).unwrap();
        let selected: Vec<_> = state.selected(CHAT).unwrap().into_iter().map(|r| r.user_id).collect();
        assert_eq!(selected, [BOB]);
        state.validate(&USER.to_string()).unwrap();
    }

    #[test]
    fn re_enabling_never_replaces_the_last_recipient_who_left() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        state.enable_chat(CHAT, group(&[BOB, CAROL])).unwrap();
        assert_eq!(state.selected(CHAT).unwrap().len(), 1);
        trust(&mut state, CAROL);
        for _ in 0..2 {
            let chat = state.conversations.get_mut(CHAT).unwrap();
            chat.enabled = false;
            chat.review_required = None;
            state.enable_chat(CHAT, group(&[CAROL])).unwrap();
            assert!(state.conversations[CHAT].protected());
            assert_eq!(state.channel_status(CHAT), ChannelStatus::NeedsReview);
            assert!(state.resume_id(USER, CHAT).is_none());
            assert!(state.conversations[CHAT].selected_recipients.is_empty());
            state.validate(&USER.to_string()).unwrap();
        }
    }

    #[test]
    fn an_off_groups_history_uses_the_members_in_the_menu_without_changing_the_selection() {
        let mut state = State::new(identity());
        let old = group(&[BOB, CAROL]);
        state.configure(CHAT, old.clone(), &[BOB.into()]).unwrap();
        let meta = ChannelMeta {
            group: true,
            name: None,
            participants: [CAROL, DAN].map(|id| Participant { id: id.into(), name: id.into() }).to_vec(),
        };
        assert_eq!(state.history_participants(CHAT, Some(&meta)).unwrap(), [BOB, CAROL]);
        state.conversations.get_mut(CHAT).unwrap().enabled = false;
        assert_eq!(state.history_participants(CHAT, None).unwrap(), [BOB, CAROL]);
        let participants = state.history_participants(CHAT, Some(&meta)).unwrap();
        assert_eq!(participants, [CAROL, DAN]);
        let now = (pcem::now() - 1_420_070_400_000) << 22;
        let announcement = |id: &str, mid: u64| DiscordMessage {
            attachments: Vec::new(),
            channel_id: Some(CHAT.into()),
            id: mid.to_string(),
            author: DiscordAuthor { id: id.into() },
            content: pcem::announce(&identity(), id).unwrap(),
            edited_timestamp: None,
        };
        let rows = vec![announcement(BOB, now), announcement(DAN, now + 1)];
        reader::accept_history(&mut state, &USER.to_string(), CHAT, &participants, rows);
        assert!(state.candidate(BOB).is_none());
        assert!(state.candidate(DAN).is_some());
        assert!(state.conversations[CHAT].snapshot == old);
        assert_eq!(state.conversations[CHAT].selected_recipients[0].user_id, BOB);
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Off);
    }

    #[test]
    fn switches_keep_working_when_an_off_groups_members_changed() {
        let mut state = State::new(identity());
        for peer in [BOB, CAROL, DAN] {
            trust(&mut state, peer);
        }
        state.configure(CHAT, group(&[BOB, CAROL]), &[BOB.into()]).unwrap();
        // As turning encryption off leaves it: the selection kept, unprotected.
        state.conversations.get_mut(CHAT).unwrap().enabled = false;
        let selected = |state: &State| -> Vec<String> {
            state.conversations[CHAT].selected_recipients.iter().map(|r| r.user_id.clone()).collect()
        };
        let current = group(&[BOB, CAROL, DAN]);
        assert!(!state.review_membership(CHAT, current.clone()));
        state.change_recipient(CHAT, current.clone(), CAROL, true).unwrap();
        assert!(state.conversations[CHAT].snapshot == current);
        assert_eq!(selected(&state), [BOB, CAROL]);
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Off);
        // That explicit choice was made against the current roster. Turning
        // encryption back on keeps it, without adding Dan by default.
        let mut enabled = state.clone();
        enabled.enable_chat(CHAT, current).unwrap();
        assert_eq!(enabled.channel_status(CHAT), ChannelStatus::On);
        assert_eq!(selected(&enabled), [BOB, CAROL]);
        // Bob left: he drops out, and Dan, never chosen, stays out.
        state.change_recipient(CHAT, group(&[CAROL, DAN]), CAROL, true).unwrap();
        assert_eq!(selected(&state), [CAROL]);
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Off);
        state.validate(&USER.to_string()).unwrap();
    }

    #[test]
    fn a_pause_keeps_protection_is_no_key_problem_and_only_resume_ends_it() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        trust(&mut state, CAROL);
        let current = group(&[BOB, CAROL]);
        state.configure(CHAT, current.clone(), &[BOB.into(), CAROL.into()]).unwrap();
        state.pause(CHAT).unwrap();
        assert!(state.pause(CHAT).is_err());
        assert!(state.conversations[CHAT].protected());
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Paused);
        assert_eq!(state.blocked_reason(CHAT), "Sending is paused. Resume it from the lock");
        assert_eq!(state.resume_tag(CHAT), "Paused");
        // Leaving someone out keeps it paused.
        state.change_recipient(CHAT, current.clone(), CAROL, false).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Paused);
        // Kept on save. A build that does not know the field still blocks
        // sends, as a review.
        let saved = serde_json::to_value(&state).unwrap();
        assert_eq!(saved["conversations"][CHAT]["paused"], true);
        let restored: State = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(restored.channel_status(CHAT), ChannelStatus::Paused);
        let mut older = saved;
        older["conversations"][CHAT].as_object_mut().unwrap().remove("paused");
        let older: State = serde_json::from_value(older).unwrap();
        assert_eq!(older.channel_status(CHAT), ChannelStatus::Unverified);
        // A key that changes during a pause shows as a key problem.
        let mut changed = state.clone();
        let now = pcem::now();
        let key = identity().public(BOB).unwrap();
        changed.observe_announcement(key.clone(), now, now + 100, now);
        assert_eq!(changed.channel_status(CHAT), ChannelStatus::Unverified);
        assert_eq!(changed.blocked_reason(CHAT), "A selected key changed. Compare fingerprints before verifying");
        assert!(changed.resume_id(USER, CHAT).is_none());
        changed.verify(BOB, &key.fingerprint).unwrap();
        assert_eq!(changed.channel_status(CHAT), ChannelStatus::Unverified);
        assert_eq!(changed.resume_tag(CHAT), "Keys changed");
        let action = state.resume_id(USER, CHAT).unwrap();
        state.resume(USER, CHAT, current, &action).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        // A chat that is not paused is written as before.
        assert!(serde_json::to_value(&state).unwrap()["conversations"][CHAT].get("paused").is_none());
    }

    #[test]
    fn a_chosen_member_with_a_new_key_can_be_left_out_instead_of_verified() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        trust(&mut state, CAROL);
        let current = group(&[BOB, CAROL]);
        state.configure(CHAT, current.clone(), &[BOB.into(), CAROL.into()]).unwrap();
        let now = pcem::now();
        state.observe_announcement(identity().public(BOB).unwrap(), now, now + 100, now);
        // Bob's new key waits for verification, which the menu offers on his
        // row, and Leave out on the row under it.
        assert!(state.candidate(BOB).is_some());
        assert!(state.resume_id(USER, CHAT).is_none());
        state.change_recipient(CHAT, current.clone(), BOB, false).unwrap();
        // Leaving him out does not resume by itself; Resume sends to Carol alone.
        assert_ne!(state.channel_status(CHAT), ChannelStatus::On);
        let action = state.resume_id(USER, CHAT).unwrap();
        state.resume(USER, CHAT, current, &action).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        let selected: Vec<_> = state.selected(CHAT).unwrap().iter().map(|r| r.user_id.clone()).collect();
        assert_eq!(selected, [CAROL]);
    }
}
