//! What a conversation's encryption does as its members, their keys and the
//! account's own change. Whatever can go on safely goes on by itself; what
//! cannot stays protected, and nothing is sent.
use super::*;
use sha2::{Digest, Sha256};

impl state::Conversation {
    /// The group's members are now `snapshot`'s: who left is no recipient any
    /// more, and who joined is none until chosen.
    fn follow(&mut self, snapshot: Snapshot) {
        self.selected_recipients.retain(|to| snapshot.participant_user_ids.contains(&to.user_id));
        self.snapshot = snapshot;
        if self.review_required == Some(Review::ParticipantChanged) {
            self.enabled = true;
            self.review_required = None;
        }
        self.updated_at = pcem::now();
    }

    fn recipients(&self) -> Vec<String> {
        self.selected_recipients.iter().map(|to| to.user_id.clone()).collect()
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

    /// Only a group's first setup chooses defaults. Turned on again, it keeps
    /// the recipients who are still in it, even if that is nobody: then one
    /// is chosen before anything is sent.
    pub(super) fn enable_chat(&mut self, channel: &str, snapshot: Snapshot) -> Result<()> {
        if let Some(chat) = self.conversations.get_mut(channel) {
            if chat.protected() {
                return Ok(());
            }
            if chat.snapshot.kind == Kind::GroupDm && snapshot.kind == Kind::GroupDm {
                chat.follow(snapshot.clone());
                chat.enabled = true;
                let selected = chat.recipients();
                return if selected.is_empty() { Ok(()) } else { self.configure(channel, snapshot, &selected) };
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

    /// A chat as **Pause** left it in versions before 0.4.12: no sends until
    /// Resume, and still protected. The review it also sets blocks them in
    /// Phoenix builds that do not know `paused`.
    #[cfg(test)]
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

    /// Takes note that a protected group's members changed. Sending goes on
    /// to the recipients who are still in it.
    pub(super) fn follow_members(&mut self, channel: &str, snapshot: Snapshot) -> bool {
        let Some(chat) = self.conversations.get_mut(channel) else {
            return false;
        };
        if !chat.protected() || chat.snapshot.kind != Kind::GroupDm || chat.snapshot == snapshot {
            return false;
        }
        chat.follow(snapshot);
        true
    }

    /// Includes or leaves out `peer` in a group, against its live members
    /// `snapshot`. Chosen recipients still there stay chosen, and once every
    /// one of them has a verified key, sending goes on.
    pub(super) fn change_recipient(
        &mut self,
        channel: &str,
        snapshot: Snapshot,
        peer: &str,
        include: bool,
    ) -> Result<()> {
        if snapshot.kind != Kind::GroupDm {
            return Err("Recipients are chosen in groups only");
        }
        if include && !self.trusted_peers.get(peer).is_some_and(|p| !p.key_changed) {
            return Err("Verify their key first");
        }
        let chat = self.conversations.get_mut(channel).ok_or("Turn on Encrypt first")?;
        chat.follow(snapshot.clone());
        let mut selected: BTreeSet<_> = chat.recipients().into_iter().collect();
        if include {
            selected.insert(peer.to_owned());
        } else {
            selected.remove(peer);
        }
        if selected.is_empty() {
            return Err("Someone has to be able to read your messages");
        }
        let (enabled, paused) = (chat.enabled, chat.paused);
        let review = chat.review_required.filter(|&review| review == Review::LocalIdentityChanged);
        let selected: Vec<_> = selected.into_iter().collect();
        self.configure(channel, snapshot, &selected)?;
        let chat = self.conversations.get_mut(channel).expect("configured above");
        chat.enabled = enabled;
        chat.review_required = review;
        chat.paused = paused;
        Ok(())
    }

    /// Whether nothing can be sent in `channel` until `peer` shares a key,
    /// as far as this account has seen.
    pub(super) fn waits_for_key(&self, channel: &str, peer: &str) -> bool {
        self.conversations
            .get(channel)
            .is_some_and(|chat| chat.protected() && chat.selected_recipients.iter().any(|to| to.user_id == peer))
            && !self.trusted_peers.contains_key(peer)
            && self.candidate(peer).is_none()
    }

    /// What sending in a protected chat waits for: the lock says it, and the
    /// menu has the row that ends it.
    pub(super) fn blocked_reason(&self, channel: &str) -> &'static str {
        let Some(chat) = self.conversations.get(channel).filter(|c| c.protected()) else {
            return "Encryption is not set up here";
        };
        if chat.selected_recipients.is_empty() {
            return "No recipients";
        }
        for recipient in &chat.selected_recipients {
            if self.trusted_peers.get(&recipient.user_id).is_some_and(|peer| !peer.key_changed) {
                continue;
            }
            return match (chat.snapshot.kind == Kind::Dm, self.candidate(&recipient.user_id).is_some()) {
                (true, true) => "Verify their key",
                (true, false) => "Waiting for their key",
                (false, true) => "Verify a member's key",
                (false, false) => "Waiting for a member's key",
            };
        }
        if chat.review_required == Some(Review::LocalIdentityChanged) { "Share your new key" } else { "Paused" }
    }

    /// `peer`'s key was verified: every chat that waited for no more than
    /// that goes on, with this key.
    pub(super) fn key_verified(&mut self, peer: &str) {
        let waited: Vec<_> = self
            .conversations
            .iter()
            .filter(|(_, chat)| {
                chat.review_required != Some(Review::LocalIdentityChanged)
                    && chat.selected_recipients.iter().any(|to| to.user_id == peer)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for channel in waited {
            self.go_on(&channel);
        }
    }

    /// The account's key was posted in `channel`: a chat that waited for its
    /// members to be given a new one goes on.
    pub(super) fn own_key_shared(&mut self, channel: &str) -> bool {
        let Some(chat) = self.conversations.get_mut(channel) else { return false };
        if chat.review_required != Some(Review::LocalIdentityChanged) {
            return false;
        }
        chat.review_required = None;
        chat.enabled = true;
        self.go_on(channel);
        true
    }

    /// Sends to the same recipients again if every one of them has a
    /// verified key now. A paused chat stays paused.
    fn go_on(&mut self, channel: &str) {
        let Some(chat) = self.conversations.get(channel).filter(|chat| chat.protected() && !chat.paused) else { return };
        let selected = chat.recipients();
        if selected.iter().all(|to| self.trusted_peers.get(to).is_some_and(|peer| !peer.key_changed)) {
            let _ = self.configure(channel, chat.snapshot.clone(), &selected);
        }
    }

    /// The Resume button of a chat that only that holds back: one that an
    /// earlier version paused, or left for the user to look at. It is bound
    /// to the account, members, recipients and keys it is shown with.
    pub(super) fn resume_id(&self, user: u64, channel: &str) -> Option<String> {
        let chat = self.conversations.get(channel)?;
        if !chat.protected()
            || chat.selected_recipients.is_empty()
            || chat.review_required == Some(Review::LocalIdentityChanged)
            || self.channel_status(channel) == ChannelStatus::On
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
        if self.channel_status(id) == ChannelStatus::On {
            // The first of two clicks did it.
            return Ok(());
        }
        if self.resume_id(user, id).as_deref() != Some(action) {
            return Err("This conversation changed. Try again");
        }
        self.follow_members(id, snapshot.clone());
        let selected = self.conversations[id].recipients();
        if selected.is_empty() {
            return Err(self.blocked_reason(id));
        }
        self.configure(id, snapshot, &selected)
    }
}

impl Shared {
    pub(super) fn resume_chat(&self, channel: u64, action: &str) -> Result<()> {
        let user = self.user()?;
        let snapshot = self.snapshot(user, channel)?;
        if self.user()? != user {
            return Err("The signed-in account changed");
        }
        let id = channel.to_string();
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.resume(user, &id, snapshot, action)?;
        self.messaging
            .set_protected(user, channel, true)
            .map_err(|_| "ProtonnCord could not protect this conversation")?;
        account.save(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use menu::{Item, View};
    const USER: u64 = 1250000000000000001;
    const BOB: &str = "1250000000000000002";
    const CAROL: &str = "1250000000000000003";
    const DAN: &str = "1250000000000000004";
    const CHAT: &str = "1250000000000000005";
    const EVE: &str = "1250000000000000006";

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

    fn members(ids: &[&str]) -> ChannelMeta {
        ChannelMeta {
            name: None,
            group: true,
            participants: ids.iter().map(|&id| Participant { id: id.into(), name: id.into() }).collect(),
        }
    }

    /// The group's menu, each row as its title and control.
    fn menu(state: &State, ids: &[&str]) -> Vec<String> {
        View { user: USER, state, channel: CHAT, members: Some(&members(ids)), lacking: false, shared: false }
            .rows()
            .iter()
            .map(|row| match row {
                Item::Text { title } => title.clone(),
                Item::Section { title } => format!("# {title}"),
                Item::Button { title, label, .. } => format!("{title} [{label}]"),
                Item::Switch { title, checked, .. } => format!("{title} ({})", if *checked { "on" } else { "off" }),
            })
            .collect()
    }

    fn selected(state: &State) -> Vec<&str> {
        state.conversations[CHAT].selected_recipients.iter().map(|to| to.user_id.as_str()).collect()
    }

    /// A new key of `id`'s is posted.
    fn replace_key(state: &mut State, id: &str) -> String {
        let now = pcem::now();
        let key = identity().public(id).unwrap();
        state.observe_announcement(key.clone(), now, now + 100, now);
        key.fingerprint
    }

    #[test]
    fn the_lock_is_green_while_messages_are_encrypted_and_says_for_how_many() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        state.enable_chat(CHAT, group(&[BOB, CAROL])).unwrap();
        let face = |state: &State| menu::lock_face(state, CHAT, state.channel_status(CHAT));
        assert_eq!(face(&state), (COMPOSER_ACTIVE, "Encrypted for 1 of 2".into()));
        trust(&mut state, CAROL);
        state.change_recipient(CHAT, group(&[BOB, CAROL]), CAROL, true).unwrap();
        assert_eq!(face(&state), (COMPOSER_ACTIVE, "Encrypted".into()));
        state.pause(CHAT).unwrap();
        assert_eq!(face(&state), (COMPOSER_WARNING, "Paused".into()));
        assert_eq!(menu::lock_face(&state, "", ChannelStatus::Off).0, COMPOSER_NEUTRAL);
    }

    #[test]
    fn a_groups_menu_has_a_switch_for_each_member_and_keys_to_verify_first() {
        let ids = [BOB, CAROL, DAN, EVE];
        let mut state = State::new(identity());
        for id in [BOB, CAROL, DAN] {
            trust(&mut state, id);
        }
        // Off, there is nothing to do but turn it on, or verify a new key.
        assert_eq!(menu(&state, &ids), ["Encrypt (off)"]);
        let fresh = replace_key(&mut state, EVE);
        assert_eq!(menu(&state, &ids), ["Encrypt (off)".to_owned(), "# Recipients".into(), format!("{EVE} [Verify]")]);
        state.verify(EVE, &fresh).unwrap();
        state.configure(CHAT, group(&ids), &[BOB.into(), CAROL.into()]).unwrap();
        replace_key(&mut state, CAROL);
        state.trusted_peers.remove(EVE);
        assert_eq!(menu(&state, &ids), [
            "Encrypt (on)".to_owned(),
            "# Recipients".into(),
            format!("{CAROL} · new key [Verify]"),
            format!("{CAROL} [Leave out]"),
            format!("{BOB} (on)"),
            format!("{DAN} (off)"),
            format!("{EVE} · no key"),
        ]);
        // Every group fits in one menu, whatever is asked about its members.
        let many: Vec<String> = (0..pcem::MAX_RECIPIENTS).map(|n| (1250000000000000100 + n as u64).to_string()).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        for id in &many {
            trust(&mut state, id);
        }
        state.configure(CHAT, group(&many), &group(&many).participant_user_ids).unwrap();
        for id in &many {
            replace_key(&mut state, id);
        }
        assert!(menu(&state, &many).len() <= 60);
    }

    #[test]
    fn someone_always_stays_able_to_read() {
        let ids = [BOB, CAROL];
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        trust(&mut state, CAROL);
        state.configure(CHAT, group(&ids), &[BOB.into()]).unwrap();
        assert!(state.change_recipient(CHAT, group(&ids), BOB, false).is_err());
        assert_eq!(selected(&state), [BOB]);
        // Nor is the last one offered to be left out for a new key.
        replace_key(&mut state, BOB);
        assert!(!menu(&state, &ids).iter().any(|row| row.contains("Leave out")));
        state.change_recipient(CHAT, group(&ids), CAROL, true).unwrap();
        assert!(menu(&state, &ids).contains(&format!("{BOB} [Leave out]")));
    }

    #[test]
    fn verifying_a_new_key_is_all_it_takes_to_send_again_wherever_it_was_waited_for() {
        const OTHER: &str = "1250000000000000009";
        let mut state = State::new(identity());
        for id in [BOB, CAROL] {
            trust(&mut state, id);
        }
        state.configure(CHAT, group(&[BOB, CAROL]), &[BOB.into(), CAROL.into()]).unwrap();
        let dm = Snapshot { kind: Kind::Dm, participant_user_ids: vec![BOB.into()] };
        state.configure(OTHER, dm.clone(), &dm.participant_user_ids).unwrap();
        let verify = |state: &mut State, id: &str, key: &str| {
            state.verify(id, key).unwrap();
            state.key_verified(id);
        };
        let key = replace_key(&mut state, BOB);
        assert_eq!(state.blocked_reason(OTHER), "Verify their key");
        assert_eq!(state.blocked_reason(CHAT), "Verify a member's key");
        // In a chat with two new keys, both.
        let mut both = state.clone();
        let carols = replace_key(&mut both, CAROL);
        verify(&mut both, BOB, &key);
        assert_eq!((both.channel_status(OTHER), both.channel_status(CHAT) == ChannelStatus::On), (ChannelStatus::On, false));
        verify(&mut both, CAROL, &carols);
        assert_eq!(both.channel_status(CHAT), ChannelStatus::On);
        // What else holds a chat back still does.
        let mut paused = state.clone();
        paused.conversations.get_mut(CHAT).unwrap().paused = true;
        verify(&mut paused, BOB, &key);
        assert_ne!(paused.channel_status(CHAT), ChannelStatus::On);
        assert_eq!(paused.blocked_reason(CHAT), "Paused");
        let mut own = state.clone();
        own.replace_identity(identity(), &USER.to_string(), pcem::now()).unwrap();
        verify(&mut own, BOB, &key);
        assert_eq!((own.channel_status(CHAT), own.blocked_reason(CHAT)), (ChannelStatus::NeedsReview, "Share your new key"));
        assert!(own.resume_id(USER, CHAT).is_none());
        assert!(own.own_key_shared(CHAT));
        assert_eq!((own.channel_status(CHAT), own.channel_status(OTHER)), (ChannelStatus::On, ChannelStatus::NeedsReview));
        own.validate(&USER.to_string()).unwrap();
    }

    #[test]
    fn a_group_goes_on_when_its_members_change_without_a_newcomer_reading_it() {
        let mut state = State::new(identity());
        for peer in [BOB, CAROL, DAN] {
            trust(&mut state, peer);
        }
        state.configure(CHAT, group(&[BOB, CAROL]), &[BOB.into(), CAROL.into()]).unwrap();
        assert!(!state.follow_members(CHAT, group(&[BOB, CAROL])));
        assert!(state.follow_members(CHAT, group(&[BOB, DAN])));
        assert_eq!(selected(&state), [BOB]);
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        // The last recipient left: nobody takes their place.
        assert!(state.follow_members(CHAT, group(&[DAN])));
        assert!(selected(&state).is_empty() && state.conversations[CHAT].protected());
        assert_eq!((state.channel_status(CHAT), state.blocked_reason(CHAT)), (ChannelStatus::Unverified, "No recipients"));
        assert!(state.resume_id(USER, CHAT).is_none());
        state.validate(&USER.to_string()).unwrap();
        state.change_recipient(CHAT, group(&[DAN]), DAN, true).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
    }

    #[test]
    fn a_review_of_members_an_earlier_version_asked_for_is_over() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        state.configure(CHAT, group(&[BOB, CAROL]), &[BOB.into()]).unwrap();
        let mut saved = serde_json::to_value(&state).unwrap();
        saved["conversations"][CHAT]["reviewRequired"] = "participant_changed".into();
        saved["conversations"][CHAT]["previousMembers"] = serde_json::json!([BOB, DAN]);
        let mut state: State = serde_json::from_value(saved).unwrap();
        state.validate(&USER.to_string()).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        // One that was off is protected as it was, and on.
        state.conversations.get_mut(CHAT).unwrap().enabled = false;
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        assert!(state.follow_members(CHAT, group(&[BOB])));
        assert!(state.conversations[CHAT].enabled && state.conversations[CHAT].review_required.is_none());
    }

    #[test]
    fn leaving_out_who_has_no_key_is_all_it_takes_to_send() {
        let mut state = State::new(identity());
        let current = group(&[BOB, CAROL]);
        state.configure(CHAT, current.clone(), &[BOB.into(), CAROL.into()]).unwrap();
        trust(&mut state, BOB);
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Unverified);
        assert_eq!(state.blocked_reason(CHAT), "Waiting for a member's key");
        assert!(state.resume_id(USER, CHAT).is_none());
        state.change_recipient(CHAT, current.clone(), CAROL, false).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        assert!(state.change_recipient(CHAT, current.clone(), CAROL, true).is_err());
        // A choice made while it is off does not turn it on.
        state.conversations.get_mut(CHAT).unwrap().enabled = false;
        trust(&mut state, CAROL);
        state.change_recipient(CHAT, current, CAROL, true).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Off);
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
            // Its key on a card is noted once, and the lock then asks for it
            // to be verified.
            let mut seen = state.clone();
            assert!(seen.waits_for_key(CHAT, BOB) && !seen.waits_for_key(CHAT, DAN) && !seen.waits_for_key("1", BOB));
            let now = pcem::now();
            seen.observe_announcement(identity().public(BOB).unwrap(), now, now, now);
            assert!(!seen.waits_for_key(CHAT, BOB));
            assert!(seen.blocked_reason(CHAT).starts_with("Verify "));
            assert!(state.blocked_reason(CHAT).starts_with("Waiting for "));
            let chat = &state.conversations[CHAT];
            assert!(chat.protected());
            let selected: Vec<_> = chat.selected_recipients.iter().map(|r| r.user_id.clone()).collect();
            assert_eq!(selected, snapshot.participant_user_ids);
        }
    }

    #[test]
    fn turned_on_again_a_group_keeps_who_was_left_out_and_never_adds_anyone() {
        let mut state = State::new(identity());
        for id in [BOB, CAROL, DAN] {
            trust(&mut state, id);
        }
        state.configure(CHAT, group(&[BOB, CAROL]), &[BOB.into()]).unwrap();
        let mut again = |now: &[&str]| {
            state.conversations.get_mut(CHAT).unwrap().enabled = false;
            state.enable_chat(CHAT, group(now)).unwrap();
            // On already: nothing changes.
            state.enable_chat(CHAT, group(&[CAROL])).unwrap();
            state.validate(&USER.to_string()).unwrap();
            (state.channel_status(CHAT), selected(&state).join(" "))
        };
        assert_eq!(again(&[BOB, CAROL]), (ChannelStatus::On, BOB.into()));
        assert_eq!(again(&[BOB, CAROL, DAN]), (ChannelStatus::On, BOB.into()));
        // The one recipient left: someone has to be chosen.
        for _ in 0..2 {
            assert_eq!(again(&[CAROL]), (ChannelStatus::Unverified, String::new()));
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
    fn a_paused_chat_stays_protected_until_resume() {
        let mut state = State::new(identity());
        trust(&mut state, BOB);
        trust(&mut state, CAROL);
        let current = group(&[BOB, CAROL]);
        state.configure(CHAT, current.clone(), &[BOB.into(), CAROL.into()]).unwrap();
        state.pause(CHAT).unwrap();
        assert!(state.conversations[CHAT].protected());
        assert_eq!((state.channel_status(CHAT), state.blocked_reason(CHAT)), (ChannelStatus::Paused, "Paused"));
        assert!(menu(&state, &[BOB, CAROL]).contains(&"Paused [Resume]".to_owned()));
        // Leaving someone out keeps it paused.
        state.change_recipient(CHAT, current.clone(), CAROL, false).unwrap();
        assert_eq!(state.channel_status(CHAT), ChannelStatus::Paused);
        // Kept on save. A build that does not know the field still blocks
        // sends, as a review.
        let saved = serde_json::to_value(&state).unwrap();
        assert_eq!(saved["conversations"][CHAT]["paused"], true);
        let restored: State = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.channel_status(CHAT), ChannelStatus::Paused);
        // Resume is bound to who asked and what was shown.
        let action = state.resume_id(USER, CHAT).unwrap();
        assert!(action.len() <= 64 && action.bytes().all(|b| b.is_ascii_graphic()));
        assert!(state.resume(USER + 1, CHAT, current.clone(), &action).is_err());
        let mut changed = state.clone();
        let key = replace_key(&mut changed, BOB);
        assert!(changed.resume_id(USER, CHAT).is_none());
        changed.verify(BOB, &key).unwrap();
        changed.key_verified(BOB);
        assert!(changed.resume(USER, CHAT, current.clone(), &action).is_err());
        assert_ne!(changed.channel_status(CHAT), ChannelStatus::On);
        // Who left meanwhile is no recipient any more.
        state.resume(USER, CHAT, group(&[BOB, DAN]), &action).unwrap();
        assert_eq!((state.channel_status(CHAT), selected(&state)), (ChannelStatus::On, vec![BOB]));
        // A second click changes nothing.
        state.resume(USER, CHAT, current, &action).unwrap();
        assert_eq!(selected(&state), [BOB]);
        // A chat that is not paused is written as before.
        assert!(serde_json::to_value(&state).unwrap()["conversations"][CHAT].get("paused").is_none());
    }
}
