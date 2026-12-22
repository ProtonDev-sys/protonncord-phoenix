//! The lock in the message bar and the menu it opens: the Encrypt switch,
//! and a row for each thing there is to do before messages can be sent and
//! read. What needs nothing done is not in it, and no row explains another:
//! what a conversation can settle by itself, it does (see `chat`).
use super::*;

/// The most members listed: with Verify and Leave out on every row, they
/// still fit in the rows a menu may have.
const MOST_MEMBERS: usize = 25;

/// A row of the menu, owned so a `SettingsItem` can borrow it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Item {
    Text { title: String },
    Section { title: String },
    Button { id: String, title: String, subtitle: String, label: &'static str },
    Switch { id: String, title: String, checked: bool },
}

impl Item {
    fn text(title: impl Into<String>) -> Self {
        Self::Text { title: title.into() }
    }

    fn button(id: impl Into<String>, title: impl Into<String>, subtitle: impl Into<String>, label: &'static str) -> Self {
        Self::Button { id: id.into(), title: title.into(), subtitle: subtitle.into(), label }
    }

    fn switch(id: impl Into<String>, title: impl Into<String>, checked: bool) -> Self {
        Self::Switch { id: id.into(), title: title.into(), checked }
    }

    fn row(&self) -> SettingsItem<'_> {
        match self {
            Self::Text { title } => SettingsItem::Text { title, subtitle: "" },
            Self::Section { title } => SettingsItem::Section { title, subtitle: "" },
            Self::Button { id, title, subtitle, label } => SettingsItem::Button { id, title, subtitle, label },
            Self::Switch { id, title, checked } => SettingsItem::Switch { id, title, subtitle: "", checked: *checked },
        }
    }
}

/// Something to say where the user next looks: in a conversation's lock
/// menu, or on the settings page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Notice {
    pub(super) text: String,
    /// It is why a message was not sent.
    pub(super) refused: bool,
}

/// What is said to each account about each conversation; conversation 0 is
/// the settings page.
#[derive(Default)]
pub(super) struct Notices(BTreeMap<(u64, u64), Notice>);

impl Notices {
    /// An empty `text` says nothing more.
    pub(super) fn set(&mut self, user: u64, channel: u64, text: &str, refused: bool) {
        if text.is_empty() {
            self.0.remove(&(user, channel));
        } else {
            self.0.insert((user, channel), Notice { text: text.to_owned(), refused });
        }
    }

    pub(super) fn get(&self, user: u64, channel: u64) -> Option<&Notice> {
        self.0.get(&(user, channel))
    }

    /// The conversations `user`'s last message was not sent in, and why.
    fn refused(&self, user: u64) -> impl Iterator<Item = (u64, &str)> {
        self.0
            .iter()
            .filter(move |((to, channel), notice)| *to == user && *channel != 0 && notice.refused)
            .map(|((_, channel), notice)| (*channel, notice.text.as_str()))
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// The lock menu that is open.
#[derive(Clone, Default)]
pub(super) struct Open {
    /// Its conversation, or 0 while no menu is open.
    pub(super) channel: u64,
    /// Who opened it: a click in it is theirs alone.
    pub(super) user: u64,
    /// Share was pressed in it.
    pub(super) shared: bool,
    /// Its Encrypt was last switched off: one still being turned on is not.
    pub(super) off: bool,
    /// What it shows, to publish only what changed.
    shown: Option<(String, Vec<Item>)>,
}

impl Open {
    /// A switch in it was clicked, which the host has already moved: what
    /// the menu shows is published again, changed or not.
    pub(super) fn touch(&mut self) {
        self.shown = None;
    }
}

/// Everything a conversation's menu is made from.
pub(super) struct View<'a> {
    pub(super) user: u64,
    pub(super) state: &'a State,
    pub(super) channel: &'a str,
    /// Who is in it, once Discord has said.
    pub(super) members: Option<&'a ChannelMeta>,
    /// Someone in it may not have the account's key.
    pub(super) lacking: bool,
    /// The account's key was shared from this menu.
    pub(super) shared: bool,
}

impl View<'_> {
    pub(super) fn rows(&self) -> Vec<Item> {
        let chat = self.state.conversations.get(self.channel).filter(|chat| chat.protected());
        let mut rows = vec![Item::switch("encrypt", "Encrypt", chat.is_some())];
        if let Some(id) = self.state.resume_id(self.user, self.channel) {
            rows.push(Item::button(id, "Paused", "", "Resume"));
        }
        if let Some(peer) = self.dm_peer() {
            if let Some(candidate) = self.state.candidate(peer) {
                let known = self.state.trusted_peers.contains_key(peer);
                rows.push(verify_row(peer, candidate, if known { "Their new key" } else { "Their key" }));
            } else if chat.is_some() && self.state.trusted_peers.get(peer).is_none_or(|peer| peer.key_changed) {
                rows.push(Item::text("Waiting for their key"));
            }
        }
        let replaced = chat.is_some_and(|chat| chat.review_required == Some(Review::LocalIdentityChanged));
        if (self.lacking || replaced) && !self.shared {
            rows.push(Item::button("announce", if replaced { "Your new key" } else { "Your key" }, "", "Share"));
        }
        if let Some(meta) = self.members.filter(|meta| meta.group) {
            self.group(meta, chat, &mut rows);
        }
        rows
    }

    /// The other person of a DM: known before Discord says it where the
    /// conversation was set up before.
    fn dm_peer(&self) -> Option<&str> {
        match (self.members, self.state.conversations.get(self.channel)) {
            (Some(meta), _) if !meta.group => meta.participants.first().map(|peer| peer.id.as_str()),
            (None, Some(chat)) if chat.snapshot.kind == Kind::Dm => {
                chat.snapshot.participant_user_ids.first().map(String::as_str)
            }
            _ => None,
        }
    }

    /// A group's members, those with a key to verify first. While it is
    /// off, those are all there is to do.
    fn group(&self, meta: &ChannelMeta, chat: Option<&state::Conversation>, rows: &mut Vec<Item>) {
        let chosen = |id: &str| chat.is_some_and(|chat| chat.selected_recipients.iter().any(|to| to.user_id == id));
        let usable = |id: &str| self.state.trusted_peers.get(id).is_some_and(|peer| !peer.key_changed);
        let count = meta.participants.iter().filter(|member| chosen(&member.id)).count();
        let mut members: Vec<&Participant> = meta
            .participants
            .iter()
            .filter(|member| chat.is_some() || self.state.candidate(&member.id).is_some())
            .collect();
        if members.is_empty() {
            return;
        }
        members.sort_by_cached_key(|member| {
            let rank = match (self.state.candidate(&member.id), usable(&member.id)) {
                (Some(_), _) => 0,
                (None, true) => 1,
                (None, false) => 2,
            };
            (rank, member.name.to_lowercase())
        });
        rows.push(Item::Section { title: "Recipients".into() });
        for member in members.into_iter().take(MOST_MEMBERS) {
            let (name, id) = (menu_name(&member.name), &member.id);
            if let Some(candidate) = self.state.candidate(id) {
                let known = self.state.trusted_peers.contains_key(id);
                let title = if known { format!("{name} · new key") } else { name.clone() };
                rows.push(verify_row(id, candidate, &title));
                if chosen(id) && count > 1 {
                    rows.push(Item::button(format!("leave:{id}"), name, "", "Leave out"));
                }
            } else if usable(id) {
                rows.push(Item::switch(format!("recipient:{id}"), name, chosen(id)));
            } else if chosen(id) {
                rows.push(Item::switch(format!("recipient:{id}"), format!("{name} · no key"), true));
            } else {
                rows.push(Item::text(format!("{name} · no key")));
            }
        }
    }
}

/// The key `peer` announced, to compare before Verify trusts exactly it.
fn verify_row(peer: &str, candidate: &state::Candidate, title: &str) -> Item {
    let key = &candidate.identity.fingerprint;
    let shown = pcem::display_fingerprint(key).unwrap_or_else(|_| key.clone());
    Item::button(verify_id(peer, key), title, shown, "Verify")
}

/// What is wrong when the account's keys cannot be used at all; the poll
/// sees by itself when it is over. None if they can.
pub(super) fn trouble(status: ChannelStatus) -> Option<&'static str> {
    match status {
        ChannelStatus::Locked => Some("Signing in…"),
        ChannelStatus::Busy => Some("Another Discord is using your keys"),
        ChannelStatus::Unavailable => Some("Windows could not unlock your keys"),
        ChannelStatus::Unsaved => Some("Your last change could not be saved. Is the disk full?"),
        ChannelStatus::Failed => Some("Your keys could not be opened"),
        _ => None,
    }
}

/// The lock's colour and tooltip in conversation `id`: green while what is
/// sent is encrypted, orange while nothing is sent.
pub(super) fn lock_face(state: &State, id: &str, status: ChannelStatus) -> (u32, String) {
    match status {
        ChannelStatus::Off => (COMPOSER_NEUTRAL, "Encrypt".into()),
        ChannelStatus::On => {
            let (to, all) = state
                .conversations
                .get(id)
                .map_or((0, 0), |chat| (chat.selected_recipients.len(), chat.snapshot.participant_user_ids.len()));
            let tooltip = if to < all { format!("Encrypted for {to} of {all}") } else { "Encrypted".into() };
            (COMPOSER_ACTIVE, tooltip)
        }
        ChannelStatus::NeedsReview | ChannelStatus::Unverified | ChannelStatus::Paused => {
            (COMPOSER_WARNING, state.blocked_reason(id).into())
        }
        _ => no_keys_face(status),
    }
}

/// The lock while the account's keys cannot be used.
fn no_keys_face(status: ChannelStatus) -> (u32, String) {
    // Every start passes through signing in, which is no trouble.
    let colour = if status == ChannelStatus::Locked { COMPOSER_NEUTRAL } else { COMPOSER_DANGER };
    (colour, trouble(status).unwrap_or_default().into())
}

impl Shared {
    /// The lock's state in each known conversation, and the default for the
    /// rest. Only what changed is sent to the host.
    pub(super) fn publish_composer(&self) {
        let Ok(settings) = self.host.settings() else { return };
        let mut shown = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        let user = self.user().ok();
        let mut next = BTreeMap::new();
        match self.lock().as_ref().filter(|account| Some(account.user) == user) {
            Some(account) => {
                let state = &account.state;
                next.insert(0, lock_face(state, "", ChannelStatus::Off));
                for (id, _) in state.conversations.iter().filter(|(_, chat)| chat.protected()) {
                    let Ok(channel) = id.parse::<u64>() else { continue };
                    let status = if account.write_failed { ChannelStatus::Unsaved } else { state.channel_status(id) };
                    next.insert(channel, lock_face(state, id, status));
                }
                let notices = self.notices.lock().unwrap_or_else(PoisonError::into_inner);
                for (channel, why) in notices.refused(account.user) {
                    if next.get(&channel).is_none_or(|face| face.0 == COMPOSER_ACTIVE) {
                        next.insert(channel, (COMPOSER_WARNING, why.into()));
                    }
                }
            }
            None => {
                next.insert(0, no_keys_face(self.readiness()));
            }
        }
        for &channel in shown.keys().filter(|channel| !next.contains_key(channel)) {
            let _ = settings.set_composer(channel, COMPOSER_HIDDEN, "");
        }
        for (&channel, face) in next.iter().filter(|(channel, face)| shown.get(channel) != Some(face)) {
            set_lock(settings, channel, face.0, &face.1);
        }
        *shown = next;
    }

    /// Why the account's keys cannot be used, as the background poll last
    /// found.
    pub(super) fn readiness(&self) -> ChannelStatus {
        match *self.settings_readiness.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(Err(vault::VAULT_IN_USE)) => ChannelStatus::Busy,
            Some(Err(vault::VAULT_UNAVAILABLE)) => ChannelStatus::Unavailable,
            Some(Err(reason)) if reason != OPENING && reason != SIGNING_IN => ChannelStatus::Failed,
            _ => ChannelStatus::Locked,
        }
    }

    /// The conversation whose menu is open.
    pub(super) fn focus(&self) -> Option<u64> {
        let open = self.open_menu.lock().unwrap_or_else(PoisonError::into_inner);
        (open.channel != 0).then_some(open.channel)
    }

    /// Runs `change` on the menu of `channel` if it is still open.
    pub(super) fn with_menu<T>(&self, channel: u64, change: impl FnOnce(&mut Open) -> T) -> Option<T> {
        let mut open = self.open_menu.lock().unwrap_or_else(PoisonError::into_inner);
        (channel != 0 && open.channel == channel).then(|| change(&mut open))
    }

    /// Whether someone in `channel` may lack the account's key, as its
    /// latest messages last showed. None until they have.
    pub(super) fn lacking(&self, channel: u64) -> Option<bool> {
        self.lacking.lock().unwrap_or_else(PoisonError::into_inner).get(&channel).copied()
    }

    pub(super) fn set_lacking(&self, channel: u64, lacking: bool) {
        self.lacking.lock().unwrap_or_else(PoisonError::into_inner).insert(channel, lacking);
    }

    /// The lock of `channel` was clicked: its menu opens with what is known
    /// of the conversation, and then follows what Discord says now.
    pub(super) fn open_menu(&self, channel: u64) {
        // Noted before anything that may wait: every event has a thread of
        // its own, and a menu closed meanwhile must not be opened after it.
        *self.open_menu.lock().unwrap_or_else(PoisonError::into_inner) = Open { channel, ..Open::default() };
        let user = self.user();
        if let Ok(user) = user {
            let _ = self.open(&mut self.lock(), user);
            self.observe_announced(user, channel);
            self.with_menu(channel, |open| open.user = user);
        }
        self.publish_composer_menu(channel);
        if let Ok(user) = user {
            if let Err(reason) = self.settle(user, channel) {
                self.host.log(LogLevel::DEBUG, reason);
            }
            self.refresh_menu(user, channel);
        }
    }

    /// Asks Discord who is in the conversation and what was posted there
    /// lately, such as a key, for the menu open on it.
    pub(super) fn refresh_menu(&self, user: u64, channel: u64) {
        if self.lock().as_ref().is_none_or(|account| account.user != user) {
            return;
        }
        // Opened while Discord was signing in, it is now theirs.
        self.with_menu(channel, |open| {
            if open.user == 0 {
                open.user = user;
            }
        });
        // Who a DM is with never changes.
        let known = self
            .channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&channel)
            .is_some_and(|meta| !meta.group);
        if !known {
            if let Err(reason) = self.refresh_channel_meta(user, channel) {
                self.host.log(LogLevel::DEBUG, reason);
            }
            self.publish_composer_menu(channel);
        }
        self.refresh_channel_history(user, channel, &channel.to_string(), &user.to_string());
        self.publish_composer();
        self.publish_composer_menu(channel);
    }

    /// The menu of `channel` was closed. What it said has been read.
    pub(super) fn close_menu(&self, channel: u64) {
        let Some(user) = self.with_menu(channel, |open| std::mem::take(open).user) else { return };
        self.notices.lock().unwrap_or_else(PoisonError::into_inner).set(user, channel, "", false);
        if let Ok(settings) = self.host.settings() {
            let _ = settings.set_composer_menu(channel, "", "", &[]);
        }
        self.publish_composer();
    }

    /// Puts what the menu of `channel` shows now in it, if it is open and
    /// shows something else.
    pub(super) fn publish_composer_menu(&self, channel: u64) {
        let Ok(settings) = self.host.settings() else { return };
        let Some(open) = self.with_menu(channel, |open| open.clone()) else { return };
        let (user, status) = (self.user().ok(), self.status(channel));
        let meta = self.channels.lock().unwrap_or_else(PoisonError::into_inner).get(&channel).cloned();
        let name = meta.as_ref().map(menu_conversation_name).unwrap_or_default();
        let mut items = Vec::new();
        if let Some(warning) = page::display_warning(self.projector_status.load(Ordering::Acquire)) {
            items.push(Item::text(warning));
        }
        let notice = self.notices.lock().unwrap_or_else(PoisonError::into_inner).get(open.user, channel).cloned();
        if let Some(trouble) = trouble(status) {
            items.push(Item::text(trouble));
        } else {
            let slot = self.lock();
            let Some(account) = slot.as_ref().filter(|account| Some(account.user) == user) else { return };
            let channel_id = channel.to_string();
            // What a message waited for has a row of its own.
            if let Some(notice) = notice.filter(|notice| notice.text != account.state.blocked_reason(&channel_id)) {
                items.push(Item::text(notice.text));
            }
            items.extend(
                View {
                    user: account.user,
                    state: &account.state,
                    channel: &channel_id,
                    members: meta.as_ref(),
                    lacking: self.lacking(channel) == Some(true),
                    shared: open.shared,
                }
                .rows(),
            );
        }
        let next = Some((name, items));
        // Said to the host with the menu held: a slower thread never puts
        // an older state over a newer one's.
        self.with_menu(channel, |open| {
            if open.shown != next
                && let Some((name, items)) = &next
            {
                let rows: Vec<_> = items.iter().map(Item::row).collect();
                let _ = settings.set_composer_menu(channel, "Secure Messaging", name, &rows);
                open.shown.clone_from(&next);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: u64 = 1250000000000000001;
    const BOB: &str = "1250000000000000002";
    const CHAT: &str = "1250000000000000005";

    fn identity() -> pcem::Identity {
        pcem::Identity::generate(pcem::now()).unwrap()
    }

    /// The menu's rows as `title`, with a switch's state or a button's label.
    fn plain(state: &State, members: Option<&ChannelMeta>, lacking: bool, shared: bool) -> Vec<String> {
        View { user: USER, state, channel: CHAT, members, lacking, shared }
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

    #[test]
    fn a_dm_shows_the_switch_and_only_what_there_is_to_do() {
        let mut state = State::new(identity());
        let meta = ChannelMeta {
            name: None,
            group: false,
            participants: vec![Participant { id: BOB.into(), name: "Bob (@bob)".into() }],
        };
        let is = |state: &State, rows: &[&str]| assert_eq!(plain(state, Some(&meta), true, false), rows);
        is(&state, &["Encrypt (off)", "Your key [Share]"]);
        assert_eq!(plain(&state, None, false, false), ["Encrypt (off)"]);
        state.enable_chat(CHAT, Snapshot { kind: Kind::Dm, participant_user_ids: vec![BOB.into()] }).unwrap();
        is(&state, &["Encrypt (on)", "Waiting for their key", "Your key [Share]"]);
        // Set up before, it need not wait for Discord to say who it is with.
        assert_eq!(plain(&state, None, false, false), ["Encrypt (on)", "Waiting for their key"]);
        let now = pcem::now();
        let key = identity().public(BOB).unwrap();
        state.observe_announcement(key.clone(), now, now, now);
        is(&state, &["Encrypt (on)", "Their key [Verify]", "Your key [Share]"]);
        state.verify(BOB, &key.fingerprint).unwrap();
        is(&state, &["Encrypt (on)", "Your key [Share]"]);
        assert_eq!(plain(&state, Some(&meta), true, true), ["Encrypt (on)"], "shared from this menu");
        assert_eq!(plain(&state, Some(&meta), false, false), ["Encrypt (on)"], "everyone has the key");
        // The account's own new key is there to share, whoever had the old.
        state.replace_identity(identity(), &USER.to_string(), now).unwrap();
        assert_eq!(state.blocked_reason(CHAT), "Share your new key");
        assert_eq!(plain(&state, Some(&meta), false, false), ["Encrypt (on)", "Your new key [Share]"]);
        assert!(state.own_key_shared(CHAT) && !state.own_key_shared(CHAT));
        assert_eq!(state.channel_status(CHAT), ChannelStatus::On);
        state.observe_announcement(identity().public(BOB).unwrap(), now, now + 100, now);
        assert_eq!(plain(&state, Some(&meta), false, false), ["Encrypt (on)", "Their new key [Verify]"]);
        assert!(!pcem::is_wire(state.blocked_reason(CHAT)));
    }

    #[test]
    fn a_vault_problem_is_red_and_signing_in_is_not() {
        for status in [ChannelStatus::Busy, ChannelStatus::Unavailable, ChannelStatus::Unsaved, ChannelStatus::Failed] {
            assert_eq!(no_keys_face(status), (COMPOSER_DANGER, trouble(status).unwrap().to_owned()));
        }
        assert_eq!(no_keys_face(ChannelStatus::Locked).0, COMPOSER_NEUTRAL);
        assert!(trouble(ChannelStatus::On).is_none() && trouble(ChannelStatus::Paused).is_none());
    }

    #[test]
    fn what_is_said_belongs_to_one_account_and_conversation() {
        let mut notices = Notices::default();
        notices.set(USER, 5, "Too long", true);
        notices.set(USER, 6, "Try again", false);
        notices.set(USER, 0, "Importing", false);
        assert_eq!(notices.get(USER, 5).map(|notice| notice.text.as_str()), Some("Too long"));
        assert_eq!(notices.get(USER + 1, 5), None);
        assert_eq!(notices.refused(USER).collect::<Vec<_>>(), [(5, "Too long")]);
        notices.set(USER, 6, "", false);
        assert_eq!(notices.get(USER, 6), None);
        assert!(notices.get(USER, 5).is_some());
    }
}
