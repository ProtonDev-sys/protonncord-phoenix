//! PCEM secure messaging service. The lock in a DM's message bar turns a
//! conversation's encryption on and off and shows who it is encrypted to.
//! The settings page manages identity and vault import.

mod chat;
mod files;
mod forward;
mod keycard;
mod menu;
mod onekey;
mod page;
mod parsed;
mod prepared;
mod previews;
mod reader;
mod replay;
#[cfg(test)]
mod speed;
mod state;
mod vault;
mod webauthn;

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_CLOSED_EVENT_ID, COMPOSER_DANGER, COMPOSER_DMS_ONLY, COMPOSER_EVENT_ID,
    COMPOSER_HIDDEN, COMPOSER_NEUTRAL, COMPOSER_NOTIFY_CLOSE, COMPOSER_WARNING,
    Desktop, Devices, FileToSeal, Host, LogLevel, Messaging, PcStr, Plugin, PreparedFiles, SealedFiles, Settings, SettingsItem,
    Status, TaskHandle, TimerAction, export_plugin,
};
use page::{OPENING, SIGNING_IN};
use protonncord_pcem as pcem;
use serde::Deserialize;
use state::{ChannelStatus, Incoming, Kind, Review, Snapshot, State};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ffi::c_void,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use vault::{LegacyVaultStatus, Vault};

/// How often an open lock menu asks Discord for the conversation's members
/// and latest messages. Without one, every other turn sees that the account
/// is still the one signed in, and nothing is asked of Discord.
const POLL: Duration = Duration::from_secs(3);
/// How many outgoing counters the vault file counts as used ahead of the
/// sends that use them, so a send need not write it: this many, or for an
/// identity shared with the old client, whose counters are the time in
/// microseconds, a minute's worth.
const COUNTERS_AHEAD: u64 = 64;
const COUNTERS_AHEAD_BY_CLOCK: u64 = 60 * 1_000_000;
const NO_MEMBERS: &str = "Discord did not say who is in this conversation. Try again";
/// Why an account that does not encrypt a conversation cannot send there: the
/// host lets nothing readable into one that any account here encrypts.
const ENCRYPTED_ELSEWHERE: &str = "Your other account encrypts this chat. Turn on encryption to send";
const ATTACHMENT_CACHE_TTL: Duration = Duration::from_secs(600);
const ATTACHMENT_CACHE_MAX_ENTRIES: usize = 2048;
const CHANNEL_LATEST_TTL: Duration = Duration::from_secs(10);
const RECENT_SENT_MAX_BUNDLES: usize = 16;
const RECENT_SENT_MAX_BYTES: usize = 64 * 1024 * 1024;
const LOCAL_CONTENT_SCAN_VERSION: i32 = -1;
type Result<T> = std::result::Result<T, &'static str>;

/// In-memory cache of Discord attachment metadata (`id`, `filename`, `size`,
/// `url`) populated from channel message fetches and shared across concurrent
/// projection workers. Coalesces concurrent fetches for the same channel.
#[derive(Default)]
struct AttachmentMetaCache {
    epoch: u64,
    entries: HashMap<(u64, u64), (Vec<reader::RemoteFile>, Instant)>,
    order: VecDeque<(u64, u64)>,
    latest_fetched: HashMap<u64, Instant>,
    in_flight: HashMap<u64, Arc<(Mutex<bool>, Condvar)>>,
}

impl AttachmentMetaCache {
    fn get(&self, channel: u64, message_id: u64) -> Option<Vec<reader::RemoteFile>> {
        let (files, inserted) = self.entries.get(&(channel, message_id))?;
        (inserted.elapsed() < ATTACHMENT_CACHE_TTL).then(|| files.clone())
    }

    fn needs_latest(&self, channel: u64) -> bool {
        self.latest_fetched
            .get(&channel)
            .is_none_or(|t| t.elapsed() >= CHANNEL_LATEST_TTL)
    }

    fn forget(&mut self, channel: u64, message: u64) {
        let key = (channel, message);
        if self.entries.remove(&key).is_some() {
            self.order.retain(|entry| *entry != key);
        }
    }

    fn insert_messages(&mut self, channel: u64, messages: &[DiscordMessage], mark_latest: bool) {
        let now = Instant::now();
        if mark_latest {
            self.latest_fetched.insert(channel, now);
        }
        for msg in messages {
            if msg.attachments.is_empty() {
                continue;
            }
            let Ok(mid) = msg.id.parse::<u64>() else {
                continue;
            };
            let key = (channel, mid);
            let existed = self
                .entries
                .insert(key, (msg.attachments.clone(), now))
                .is_some();
            if !existed {
                self.order.push_back(key);
            }
            while self.entries.len() > ATTACHMENT_CACHE_MAX_ENTRIES {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
        }
    }

    fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.in_flight.clear();
        self.entries.clear();
        self.order.clear();
        self.latest_fetched.clear();
    }
}

struct SentFile {
    name: String,
    mime: String,
    data: zeroize::Zeroizing<Vec<u8>>,
    spoiler: bool,
    width: Option<u32>,
    height: Option<u32>,
}

struct SentBundle {
    key: (u64, [u8; 16], [u8; 32]),
    bytes: usize,
    files: Vec<SentFile>,
}

/// Bounded zeroizing RAM cache of recently sent PCAF bundles so the sender's
/// own echoed message projects immediately without a Discord API + CDN round-trip.
#[derive(Default)]
struct RecentSentBundles {
    bundles: VecDeque<SentBundle>,
    total_bytes: usize,
}

impl RecentSentBundles {
    /// Whether files of these sizes can be kept at all: checked before
    /// they are copied for the cache, so a large send copies nothing.
    fn fits(mut sizes: impl Iterator<Item = usize>) -> bool {
        sizes.try_fold(RECENT_SENT_MAX_BYTES, |left, size| left.checked_sub(size)).is_some()
    }

    fn insert(
        &mut self,
        channel: u64,
        bundle_id: [u8; 16],
        root_hash: [u8; 32],
        files: Vec<SentFile>,
    ) {
        if !Self::fits(files.iter().map(|f| f.data.len())) {
            return;
        }
        let bytes: usize = files.iter().map(|f| f.data.len()).sum();
        while self.bundles.len() >= RECENT_SENT_MAX_BUNDLES
            || self.total_bytes.saturating_add(bytes) > RECENT_SENT_MAX_BYTES
        {
            let Some(evicted) = self.bundles.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.bundles.push_back(SentBundle {
            key: (channel, bundle_id, root_hash),
            bytes,
            files,
        });
    }

    fn get(
        &self,
        channel: u64,
        bundle_id: [u8; 16],
        root_hash: [u8; 32],
    ) -> Option<Vec<pcem::attachment::OpenFile>> {
        let key = (channel, bundle_id, root_hash);
        let bundle = self.bundles.iter().rev().find(|b| b.key == key)?;
        Some(
            bundle
                .files
                .iter()
                .map(|f| pcem::attachment::OpenFile {
                    name: f.name.clone(),
                    mime: f.mime.clone(),
                    data: zeroize::Zeroizing::new(f.data.to_vec()),
                    spoiler: f.spoiler,
                    width: f.width,
                    height: f.height,
                    duration: None,
                    waveform: None,
                    description: None,
                })
                .collect(),
        )
    }

    fn clear(&mut self) {
        self.bundles.clear();
        self.total_bytes = 0;
    }
}

#[derive(Clone)]
struct Participant {
    id: String,
    name: String,
}

#[derive(Clone)]
struct ChannelMeta {
    name: Option<String>,
    group: bool,
    participants: Vec<Participant>,
}

/// Each account's state as last loaded or saved. Decryption reads it
/// without the account lock, which history checks and vault writes hold for
/// whole network pages and disk flushes; Phoenix's UI thread must never wait
/// for those. Phoenix keeps every signed-in account connected, so the state
/// of an account opened before stays here when another is opened: its rows
/// still open while Phoenix shows it.
#[derive(Default)]
struct Keys(RwLock<BTreeMap<u64, Arc<State>>>);

impl Keys {
    fn get(&self, user: u64) -> Option<Arc<State>> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).get(&user).cloned()
    }

    fn set(&self, user: u64, state: Arc<State>) {
        self.0.write().unwrap_or_else(PoisonError::into_inner).insert(user, state);
    }

    /// The accounts whose state is here.
    fn users(&self) -> Vec<u64> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).keys().copied().collect()
    }

    fn clear(&self) {
        self.0.write().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

/// The account's own message whose editor is open, as the server has it:
/// looked up while the user edits, so saving does not wait for it.
struct Editing {
    user: u64,
    channel: u64,
    message: DiscordMessage,
    at: Instant,
}

/// How long the server's copy of a message being edited is believed.
const EDITING_FOR: Duration = Duration::from_secs(10 * 60);

/// A send must still have the selection it started with after slow work
/// such as fetching a group roster or preparing an encrypted attachment.
struct Destination {
    user: u64,
    channel: u64,
    chat: state::Conversation,
}

impl Destination {
    fn check(&self, account: &Account) -> Result<()> {
        if account.user != self.user {
            return Err("The signed-in account changed");
        }
        let id = self.channel.to_string();
        if account.write_failed || account.state.channel_status(&id) != ChannelStatus::On {
            return Err(account.blocked_reason(&id));
        }
        if account.state.conversations.get(&id) != Some(&self.chat) {
            return Err("The conversation changed while this was prepared. Send it again");
        }
        Ok(())
    }
}

struct Account {
    user: u64,
    vault: Vault,
    state: State,
    keys: Arc<Keys>,
    write_failed: bool,
    /// The highest outgoing counter the vault file counts as used. Sends up
    /// to it write nothing.
    reserved: u64,
    pending_history: HistoryRequests,
    legacy_status: LegacyVaultStatus,
}

#[derive(Default)]
struct HistoryRequests {
    pending: BTreeMap<u64, Arc<()>>,
    // Hash the complete fetched page, not just accepted messages. Normal
    // chat and announcements are deliberately absent from accepted rows.
    verified: Option<(u64, [u8; 32], Vec<String>, Instant)>,
}

impl HistoryRequests {
    fn unchanged(&self, channel: u64, digest: &[u8; 32], members: &[String]) -> bool {
        self.verified.as_ref().is_some_and(|(id, saved, roster, at)| {
            *id == channel && digest == saved && roster == members && at.elapsed() < Duration::from_secs(60)
        })
    }

    fn start(&mut self, channel: u64) -> Option<Arc<()>> {
        if self.pending.contains_key(&channel) {
            return None;
        }
        let ticket = Arc::new(());
        self.pending.insert(channel, ticket.clone());
        Some(ticket)
    }

    // Called under the account lock before either clearing or publishing a page.
    fn finish(&mut self, channel: u64, ticket: &Arc<()>) -> bool {
        if self.pending.get(&channel).is_some_and(|pending| Arc::ptr_eq(pending, ticket)) {
            self.pending.remove(&channel);
            return true;
        }
        false
    }
}

impl Account {
    /// `user`'s account as its vault holds it.
    fn new(user: u64, vault: Vault, state: State, keys: Arc<Keys>, legacy_status: LegacyVaultStatus) -> Self {
        Self {
            user,
            vault,
            reserved: state.send_counter,
            state,
            keys,
            write_failed: false,
            pending_history: HistoryRequests::default(),
            legacy_status,
        }
    }

    fn seal_composer_text(
        &mut self,
        channel: &str,
        text: &str,
        group_membership: impl FnOnce() -> Result<Snapshot>,
    ) -> Result<String> {
        self.check_membership(channel, group_membership)?;
        self.seal_text(channel, text)
    }

    /// A group send goes to the recipients who are in the group now.
    fn check_membership(
        &mut self,
        channel: &str,
        group_membership: impl FnOnce() -> Result<Snapshot>,
    ) -> Result<()> {
        if let Some(conversation) = self.state.conversations.get(channel)
            && conversation.protected()
            && conversation.snapshot.kind == Kind::GroupDm
        {
            let snapshot = group_membership()?;
            if snapshot == conversation.snapshot {
                return Ok(());
            }
            let mut next = self.state.clone();
            next.follow_members(channel, snapshot);
            self.save_restrictions(next)?;
            if self.state.channel_status(channel) != ChannelStatus::On {
                return Err(self.blocked_reason(channel));
            }
        }
        Ok(())
    }

    /// Writes `next` to the vault file, which never goes back on a counter
    /// it counts as used.
    fn persist(&mut self, next: &State) -> Result<()> {
        let result = if next.send_counter < self.reserved {
            let mut stored = next.clone();
            stored.send_counter = self.reserved;
            self.vault.save(&stored)
        } else {
            self.vault.save(next)
        };
        if result.is_ok() {
            self.reserved = self.reserved.max(next.send_counter);
        }
        self.pending_history.verified = None;
        self.write_failed = result.is_err();
        result
    }

    fn publish_state(&mut self, next: State) {
        self.state = next;
        self.keys.set(self.user, Arc::new(self.state.clone()));
    }

    /// Saves a change that grants something. One that could not be written
    /// (an approval, an import, a Resume, a setting) does not take effect in
    /// memory, and is not committed later by an unrelated write.
    fn save(&mut self, next: State) -> Result<()> {
        self.persist(&next)?;
        self.publish_state(next);
        Ok(())
    }

    /// Saves a change that only restricts: a pause, a key change, a replay
    /// record, members who left. It takes effect at once even while it
    /// cannot be written.
    fn save_restrictions(&mut self, next: State) -> Result<()> {
        let result = self.persist(&next);
        self.publish_state(next);
        result
    }

    /// Counts `counter` as used, before the envelope sealed with it leaves.
    /// The file already does for most sends. A restart goes on after the
    /// ones it does, so none is ever used twice.
    fn spend(&mut self, counter: u64) -> Result<()> {
        if counter > self.reserved {
            let ahead = if self.state.shared_identity { COUNTERS_AHEAD_BY_CLOCK } else { COUNTERS_AHEAD };
            let mut stored = self.state.clone();
            stored.send_counter = counter.saturating_add(ahead).min(pcem::MAX_COUNTER);
            self.persist(&stored)?;
        }
        self.state.send_counter = counter;
        self.keys.set(self.user, Arc::new(self.state.clone()));
        Ok(())
    }

    fn seal_text(&mut self, id: &str, text: &str) -> Result<String> {
        let mentioned = self
            .state
            .selected(id)
            .map(|recipients| mentions(text, &self.user.to_string(), &recipients))
            .unwrap_or_default();
        self.seal_body(id, &pcem::attachment::escape_text(text), &mentioned)
    }

    /// Whether the vault says that conversation `id` is encrypted.
    fn protects(&self, id: &str) -> bool {
        self.state.conversations.get(id).is_some_and(state::Conversation::protected)
    }

    fn blocked_reason(&self, id: &str) -> &'static str {
        if self.write_failed {
            "Your last change could not be saved. Is the disk full?"
        } else {
            self.state.blocked_reason(id)
        }
    }

    /// Seals `body` exactly: escaped text, or an attachment descriptor.
    fn seal_body(&mut self, id: &str, body: &str, mentioned: &[String]) -> Result<String> {
        self.seal_after(id, body, mentioned, 0)
    }

    /// Seals `body` for conversation `id` under a counter above `previous`
    /// (0 for a new message), spending the counter only once it is sealed.
    fn seal_after(&mut self, id: &str, body: &str, mentioned: &[String], previous: u64) -> Result<String> {
        if self.write_failed || self.state.channel_status(id) != ChannelStatus::On {
            return Err(self.blocked_reason(id));
        }
        let local = self.user.to_string();
        let recipients = self
            .state
            .selected(id)
            .ok_or("Verify a member's key")?;
        // A reader keeps the newest counter of a message and refuses to go
        // back, so an edit needs a higher one. Check the exact counter we
        // will seal before spending it: the editor's earlier preview may be
        // stale, especially for a clock-based counter.
        let counter = self.state.next_counter()?;
        if counter <= previous {
            return Err("This message was sent with a newer counter, so it cannot be edited here");
        }
        // A text in a file leaves nothing to shorten but whom the envelope
        // mentions: one for a full group has no room for everyone. A group
        // is told of each message either way.
        let (detached, mut mentioned) = (body.starts_with(pcem::attachment::DETACHED_BODY), mentioned);
        let envelope = loop {
            let sealed =
                pcem::encrypt(&self.state.identity, &local, id, &recipients, body, mentioned, pcem::now(), counter);
            match (sealed, mentioned.split_last()) {
                (Err(pcem::Error::TooLong), Some((_, fewer))) if detached => mentioned = fewer,
                (Err(pcem::Error::TooLong), _) => return Err(TOO_LONG),
                (sealed, _) => break sealed.map_err(|_| "Secure Messaging could not encrypt this message")?,
            }
        };
        self.spend(counter)?;
        Ok(envelope)
    }

    /// Seals `text` as the new text of `original`, one of this account's own
    /// encrypted messages, keeping its files and stickers, and returns the
    /// envelope. Phoenix and Electron apply the same edit rules.
    fn seal_edit(
        &mut self,
        channel: &str,
        original: &DiscordMessage,
        text: &str,
        group_membership: impl FnOnce() -> Result<Snapshot>,
    ) -> Result<String> {
        self.seal_edit_as(channel, original, text, None, group_membership)
    }

    /// As `seal_edit`, with `body` in place of all the message holds: its
    /// files, sealed again, are in there, and its text or the file with it.
    fn reseal_edit(
        &mut self,
        channel: &str,
        original: &DiscordMessage,
        text: &str,
        body: &str,
        group_membership: impl FnOnce() -> Result<Snapshot>,
    ) -> Result<String> {
        self.seal_edit_as(channel, original, text, Some(body), group_membership)
    }

    fn seal_edit_as(
        &mut self,
        channel: &str,
        original: &DiscordMessage,
        text: &str,
        whole: Option<&str>,
        group_membership: impl FnOnce() -> Result<Snapshot>,
    ) -> Result<String> {
        const UNREADABLE: &str = "This message could not be authenticated, so it cannot be edited";
        let local = self.user.to_string();
        if original.author.id != local {
            return Err("Only your own encrypted messages can be edited");
        }
        let mut input = original.incoming(channel).ok_or(UNREADABLE)?;
        let envelope = self.state.parse(&original.content, channel, &local).map_err(|_| UNREADABLE)?;
        if self.state.live_conflict(original.id.parse().map_err(|_| UNREADABLE)?, &envelope)
            || !self.state.check_row(&mut input, &envelope)
        {
            return Err(UNREADABLE);
        }
        let plain = self.state.open_message(&local, &input, &envelope).map_err(|_| UNREADABLE)?;
        if envelope.counter() >= MOBILE_COUNTERS {
            return Err("Messages sent from ProtonnCord Mobile cannot be edited on desktop");
        }
        let content = pcem::attachment::parse(&plain).map_err(|_| UNREADABLE)?;
        let only_text = content.stickers.is_empty()
            && content.bundle.as_ref().is_none_or(|bundle| content.detached.is_some() && bundle.count() == 1);
        let own_files = |content: &pcem::attachment::Content| {
            content.bundle.as_ref().map_or(0, |bundle| bundle.count()) - usize::from(content.detached.is_some())
        };
        match whole {
            None if content.detached.is_some() => return Err(LONG_TEXT),
            Some(_) if !content.stickers.is_empty() => {
                return Err("Text this long cannot be edited in a message with stickers");
            }
            // An edit gives up none of the message's files.
            Some(body) if pcem::attachment::parse(body).map_or(true, |new| own_files(&new) != own_files(&content)) => {
                return Err(UNREADABLE);
            }
            _ => {}
        }
        if content.bundle.as_ref().map_or(0, |bundle| bundle.count()) != original.attachments.len() {
            return Err("The encrypted attachments of this message changed, so it cannot be edited");
        }
        if text.is_empty() && only_text {
            return Err("An encrypted message cannot be edited to be empty");
        }
        let body = match whole {
            Some(body) => zeroize::Zeroizing::new(body.to_owned()),
            None => pcem::attachment::retext(&plain, text)
                .map_err(|error| if error == pcem::Error::TooLong { TOO_LONG } else { UNREADABLE })?,
        };
        self.check_membership(channel, group_membership)?;
        if !already_readable(&self.state, channel, &envelope) {
            return Err("Not everyone here could read this message before. Send a new one instead");
        }
        let mentioned = self
            .state
            .selected(channel)
            .map(|recipients| mentions(text, &local, &recipients))
            .unwrap_or_default();
        self.seal_after(channel, &body, &mentioned, envelope.counter())
    }
}

/// Counters from here up belong to ProtonnCord Mobile, which shares the
/// account's identity; the Electron client refuses to edit over them too.
const MOBILE_COUNTERS: u64 = 1 << 52;

/// Said when an envelope does not fit in a message. The text then goes as
/// an encrypted file (`Shared::seal_files`), and this is only seen where
/// that cannot be.
const TOO_LONG: &str =
    "Encrypted message exceeds Discord's 2,000-character limit. Shorten the text or select fewer recipients";
/// Said when an edit keeps the files of a message whose text is one of
/// them. `Shared::reseal_edit` replaces it.
const LONG_TEXT: &str = "Long encrypted messages cannot be edited";

struct Shared {
    host: Host,
    messaging: Messaging,
    /// The old client's files, through the host.
    desktop: Desktop,
    /// Security keys and OneKey, through the host.
    devices: Devices,
    data: PathBuf,
    account: Mutex<Option<Account>>,
    /// Published copy of the open account's state; see `Keys`.
    keys: Arc<Keys>,
    /// What there is to say in a lock menu or on the settings page.
    notices: Mutex<menu::Notices>,
    /// The locks as the host was last told to show them.
    locks: Mutex<BTreeMap<u64, (u32, String)>>,
    open_menu: Mutex<menu::Open>,
    /// Whether someone in a conversation may lack the account's key, as far
    /// as its latest messages show.
    lacking: Mutex<BTreeMap<u64, bool>>,
    polls: AtomicU32,
    /// Last account readiness reported by the background poller.
    settings_readiness: Mutex<Option<Result<u64>>>,
    hardware_pending: AtomicBool,
    /// Whether the host can show verified messages and attachments in chat.
    projector_status: AtomicI32,
    /// How registering the notification preview went: OK, or why not.
    preview_status: AtomicI32,
    /// Cached Discord channel names and participant display names.
    channels: Mutex<BTreeMap<u64, ChannelMeta>>,
    /// Per-channel cache of Discord message attachment metadata + in-flight fetch coalescing.
    attachment_cache: Mutex<AttachmentMetaCache>,
    /// Bounded zeroizing RAM cache of recently sent bundles for instant self-projection.
    recent_sent: Mutex<RecentSentBundles>,
    /// Whether the host has files sealed here: a text too long for an
    /// envelope is then sent as one.
    seals_files: AtomicBool,
    /// Whether the host has edits sealed here that change a message's files.
    reseals_edits: AtomicBool,
    /// The texts of the account's own messages that were sent as files.
    long_texts: Mutex<prepared::LongTexts>,
    /// The sealed files of messages that are still being written.
    prepared: Mutex<prepared::Shelf>,
    /// The message whose editor opened last, as the server has it.
    editing: Mutex<Option<Editing>>,
    /// Rows' files being opened, and what the finished ones came to.
    files: Mutex<files::FileJobs>,
    /// Told when a file task is queued.
    files_ready: Condvar,
    /// Key announcements whose rows offer Verify key.
    announced: Mutex<keycard::Announcements>,
    /// Rows drawn lately that say why no account could open them: another
    /// account signed in here may.
    closed: Mutex<BTreeSet<(u64, u64)>>,
    /// This `Shared`, for events that queue work needing an `Arc`.
    this: Mutex<std::sync::Weak<Shared>>,
}

/// Shows the lock in `channel` (0: every DM and group DM without a state of
/// its own), never in a server's channels, where there is nothing to
/// encrypt. A host from before `COMPOSER_DMS_ONLY` takes the state alone.
fn set_lock(settings: Settings, channel: u64, state: u32, tooltip: &str) {
    if settings.set_composer(channel, state | COMPOSER_DMS_ONLY | COMPOSER_NOTIFY_CLOSE, tooltip)
        == Err(protoncord_phoenix_api::UNSUPPORTED)
        && settings.set_composer(channel, state | COMPOSER_DMS_ONLY, tooltip)
            == Err(protoncord_phoenix_api::UNSUPPORTED)
    {
        let _ = settings.set_composer(channel, state, tooltip);
    }
}

/// UI events from the host, on a worker thread. `user` is the plugin's
/// `Shared`, alive while the plugin's generation receives events.
unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, channel: u64, value: u8) {
    // SAFETY: see above; the ID is valid for this call.
    let (shared, id) = unsafe { (&*user.cast::<Shared>(), id.as_str()) };
    let Ok(id) = id else { return };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        shared.event(id, channel, value)
    }));
}

impl Shared {
    /// Runs `run` with the way to the old client's vault: its files as far
    /// as the user let this plugin read them, and its security key.
    fn old_vault<T>(&self, run: impl FnOnce(&vault::Outside<'_>) -> T) -> T {
        let desktop = self.desktop;
        let read = move |path: &std::path::Path, limit: u64| {
            desktop.read_file(path, usize::try_from(limit).unwrap_or(usize::MAX)).map_err(|_| ())
        };
        run(&vault::Outside { read: &read, devices: Some(self.devices), windows: vault::Windows::Host(desktop) })
    }

    fn event(&self, id: &str, channel: u64, value: u8) {
        if channel == 0 {
            return self.page_event(id, value);
        }
        if let Some(message) = files::retry_target(id) {
            // Reopen the row as it is now. The regular projector checks the
            // envelope again and coalesces requests for the same bundle.
            self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner).forget(channel, message);
            let _ = self.messaging.reproject(channel, message);
            return;
        }
        match id {
            COMPOSER_EVENT_ID => return self.open_menu(channel),
            COMPOSER_CLOSED_EVENT_ID => return self.close_menu(channel),
            _ if id.starts_with("verify:") => return self.verify_clicked(id, channel),
            _ => {}
        }
        // A click handled late may come after its menu was closed or the
        // account changed: it then does nothing.
        let Some(opened_by) = self.with_menu(channel, |open| open.user) else { return };
        let Ok(user) = self.user() else { return };
        if user != opened_by {
            return;
        }
        if id == "encrypt" {
            self.with_menu(channel, |open| open.off = value == 0);
        }
        let result = match id {
            "encrypt" if value == 0 => self.disable(user, channel),
            "encrypt" => self.enable(user, channel).inspect_err(|reason| {
                // Closed before that, the menu cannot say it: the lock does.
                if self.focus() != Some(channel) {
                    self.notices.lock().unwrap_or_else(PoisonError::into_inner).set(user, channel, reason, true);
                }
            }),
            // Its row goes with the click, so it is posted once however fast
            // the button is pressed: every click has a thread of its own.
            "announce" if self.with_menu(channel, |open| std::mem::replace(&mut open.shared, true)) == Some(false) => {
                self.post_announcement(user, channel).inspect_err(|_| {
                    self.with_menu(channel, |open| open.shared = false);
                })
            }
            "announce" => Ok(()),
            _ if id.starts_with("resume:") => self.resume_chat(user, channel, id),
            _ => {
                if let Some(peer) = id.strip_prefix("recipient:") {
                    self.toggle_recipient(user, channel, peer, value != 0)
                } else if let Some(peer) = id.strip_prefix("leave:") {
                    self.toggle_recipient(user, channel, peer, false)
                } else {
                    return;
                }
            }
        };
        self.done(user, channel, result);
    }

    /// A click on the settings page.
    fn page_event(&self, id: &str, value: u8) {
        let result = match id {
            _ if id.starts_with("link_previews:") => self.set_link_previews(id, value != 0),
            _ if id.starts_with("previews:") => self.set_previews(id, value != 0),
            "onekey" | "import" => {
                let Some(shared) = self.this.lock().unwrap_or_else(PoisonError::into_inner).upgrade() else { return };
                let queued = if id == "onekey" {
                    shared.queue_hardware(Self::setup_onekey, "Confirm on your OneKey")
                } else {
                    shared.queue_hardware(Self::import, "Importing your keys…")
                };
                // The worker says how it went.
                if queued.is_ok() {
                    return;
                }
                queued
            }
            _ => return,
        };
        if let Err(reason) = result {
            self.host.log(LogLevel::WARN, reason);
        }
        self.say(self.user().unwrap_or_default(), result.err().unwrap_or_default());
    }

    /// A Verify button, in a lock menu or in a key card's message menu.
    fn verify_clicked(&self, id: &str, channel: u64) {
        let (Some((peer, shown)), Ok(user)) = (verify_target(id), self.user()) else { return };
        let result = self.verify_peer(user, channel, peer, shown);
        // A key card's row says why its key was not trusted.
        let row = self
            .announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .note(user, channel, peer, shown, result.err());
        if let Some(message) = row {
            let _ = self.messaging.reproject(channel, message);
        }
        self.done(user, channel, result);
    }

    /// Follows a click in the lock menu of `channel`: the menu, if it is
    /// open, says why it did nothing.
    fn done(&self, user: u64, channel: u64, result: Result<()>) {
        if let Err(reason) = result {
            self.host.log(LogLevel::WARN, reason);
        }
        if self.with_menu(channel, menu::Open::touch).is_some() {
            self.notices
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .set(user, channel, result.err().unwrap_or_default(), false);
        }
        self.publish_composer();
        self.publish_composer_menu(channel);
    }

    fn user(&self) -> Result<u64> {
        self.messaging
            .account()
            .map_err(|status| {
                if status == protoncord_phoenix_api::UNSUPPORTED {
                    "This version of ProtonnCord cannot reach Discord for Secure Messaging"
                } else {
                    SIGNING_IN
                }
            })
    }

    fn lock(&self) -> MutexGuard<'_, Option<Account>> {
        self.account.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open<'a>(&self, slot: &'a mut Option<Account>, user: u64) -> Result<&'a mut Account> {
        if slot.as_ref().is_some_and(|account| account.user != user) {
            // The other account's published keys stay: see `Keys`.
            *slot = None;
            self.recent_sent.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.prepared.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.long_texts.lock().unwrap_or_else(PoisonError::into_inner).clear();
            *self.editing.lock().unwrap_or_else(PoisonError::into_inner) = None;
            self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner).clear();
            let opening = self.files.lock().unwrap_or_else(PoisonError::into_inner).clear();
            for (channel, message) in opening {
                let _ = self.messaging.reproject(channel, message);
            }
            self.channels.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.lacking.lock().unwrap_or_else(PoisonError::into_inner).clear();
            let menu = {
                let mut open = self.open_menu.lock().unwrap_or_else(PoisonError::into_inner);
                // One that is only just opening is nobody's yet.
                if open.user == 0 { menu::Open::default() } else { std::mem::take(&mut *open) }
            };
            if menu.channel != 0
                && let Ok(settings) = self.host.settings()
            {
                // What it shows is the other account's.
                let _ = settings.set_composer_menu(menu.channel, "", "", &[]);
            }
        }
        if slot.is_none() {
            let user_id = user.to_string();
            let (vault, stored) = Vault::open(&self.data, &user_id, vault::Windows::Host(self.desktop))?;
            let mut legacy_status = LegacyVaultStatus::NotChecked;
            let is_fresh_empty = |s: &State| {
                !s.shared_identity
                    && s.trusted_peers.is_empty()
                    && s.conversations.is_empty()
                    && s.send_counter == 0
            };
            let state = match stored {
                Some(state) if !is_fresh_empty(&state) => state,
                existing => {
                    // Only a fresh profile needs migration discovery. Opening
                    // an established Phoenix vault used to decrypt the old
                    // client vault as well on every plugin load.
                    legacy_status = self.old_vault(|outside| vault::legacy_status(&user_id, outside));
                    let mut migrated = None;
                    if legacy_status == LegacyVaultStatus::ReadySoftware
                        && let Ok(mut imported) = self.old_vault(|outside| vault::import(&user_id, outside))
                    {
                        imported.shared_identity = true;
                        imported.notification_previews = existing.as_ref().is_some_and(|s| s.notification_previews);
                        imported.link_previews = existing.as_ref().is_some_and(|s| s.link_previews);
                        if vault.save(&imported).is_ok() {
                            self.host.log(
                                LogLevel::INFO,
                                &format!(
                                    "Migrated {} trusted keys and {} conversations from old ProtonnCord",
                                    imported.trusted_peers.len(),
                                    imported.conversations.len()
                                ),
                            );
                            legacy_status = LegacyVaultStatus::NotFound;
                            migrated = Some(imported);
                        }
                    }
                    match migrated.or(existing) {
                        Some(state) => state,
                        None => {
                            let state = State::new(
                                pcem::Identity::generate(pcem::now())
                                    .map_err(|_| "A key could not be made for this account")?,
                            );
                            vault.save(&state)?;
                            state
                        }
                    }
                }
            };
            self.protect(user, &state)?;
            self.keys.set(user, Arc::new(state.clone()));
            *slot = Some(Account::new(user, vault, state, self.keys.clone(), legacy_status));
            // Messages no account could open may be this one's.
            for (channel, message) in std::mem::take(&mut *self.closed.lock().unwrap_or_else(PoisonError::into_inner)) {
                let _ = self.messaging.reproject(channel, message);
            }
        }
        Ok(slot.as_mut().expect("account opened"))
    }

    fn protect(&self, user: u64, state: &State) -> Result<()> {
        // Install host protection before a newly imported or opened state
        // can become usable. A partial failure leaves the installed gates on.
        for (channel, _) in state.conversations.iter().filter(|(_, c)| c.protected()) {
            let channel = channel
                .parse()
                .map_err(|_| "Invalid protected Discord channel")?;
            self.messaging
                .set_protected(user, channel, true)
                .map_err(|_| "ProtonnCord could not protect your encrypted conversations")?;
        }
        Ok(())
    }

    /// The members of `channel` other than `user`, asked as `user`: another
    /// account signed in here may be a member too, and is one like any other.
    fn snapshot(&self, user: u64, channel: u64) -> Result<Snapshot> {
        let (group, members) = self
            .messaging
            .recipients_as(user, channel)
            .map_err(|_| NO_MEMBERS)?;
        roster(user, group, members.iter().map(u64::to_string).collect())
    }

    pub(crate) fn status(&self, channel: u64) -> ChannelStatus {
        let Ok(user) = self.user() else {
            return ChannelStatus::Locked;
        };
        let mut slot = self.lock();
        match self.open(&mut slot, user) {
            Ok(account) if !account.write_failed => account.state.channel_status(&channel.to_string()),
            Ok(_) => ChannelStatus::Unsaved,
            Err(vault::VAULT_IN_USE) => ChannelStatus::Busy,
            Err(vault::VAULT_UNAVAILABLE) => ChannelStatus::Unavailable,
            Err(_) => ChannelStatus::Failed,
        }
    }

    /// Turns link previews on or off for the account the switch `id` was
    /// shown for. Rows are projected again, so they gain or lose their
    /// previews at once.
    fn set_link_previews(&self, id: &str, on: bool) -> Result<()> {
        // A click queued before an account switch must not change the next
        // account.
        let user = self.user()?;
        if id != format!("link_previews:{user}") {
            return Err("The signed-in account changed. Check this account's settings");
        }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        if account.state.link_previews != on {
            let mut next = account.state.clone();
            next.link_previews = on;
            // Off holds even if it could not be written.
            if on { account.save(next)? } else { account.save_restrictions(next)? }
        }
        drop(slot);
        let _ = self.messaging.invalidate_projections();
        Ok(())
    }

    fn enable(&self, user: u64, channel: u64) -> Result<()> {
        if self.user()? != user { return Err("The signed-in account changed"); }
        let id = channel.to_string();
        let protect = || {
            self.messaging
                .set_protected(user, channel, true)
                .map_err(|_| "ProtonnCord could not protect this conversation, so encryption stays off")
        };
        // From the click on: nothing is sent plain while Discord says who is
        // in the conversation.
        let protected = self.messaging.is_protected(user, channel) == Ok(true);
        protect()?;
        let result = (|| {
            let snapshot = self.snapshot(user, channel)?;
            if self.user()? != user { return Err("The signed-in account changed"); }
            let mut slot = self.lock();
            let account = self.open(&mut slot, user)?;
            if self.with_menu(channel, |open| open.off) == Some(true) {
                // Switched off again meanwhile.
                return Ok(false);
            }
            let mut next = account.state.clone();
            next.enable_chat(&id, snapshot)?;
            // Again, now that nothing can turn it off before it is saved.
            protect()?;
            account.save(next).map(|()| true)
        })();
        if result != Ok(true) && !protected {
            let slot = self.lock();
            if !slot.as_ref().is_some_and(|account| account.user == user && account.protects(&id)) {
                let _ = self.messaging.set_protected(user, channel, false);
            }
        }
        result.map(drop)
    }

    /// Turns encryption on in a conversation the host protects and the vault
    /// says is off, as a crash or a full disk between the two leaves it:
    /// nothing could be sent there, with nothing to say why.
    fn settle(&self, user: u64, channel: u64) -> Result<()> {
        let id = channel.to_string();
        let apart = |account: &Account| {
            !account.write_failed
                && !account.protects(&id)
                && self.messaging.is_protected(user, channel) == Ok(true)
        };
        let found = apart(self.open(&mut self.lock(), user)?);
        if !found {
            return Ok(());
        }
        let snapshot = self.snapshot(user, channel)?;
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        if !apart(account) {
            return Ok(());
        }
        let mut next = account.state.clone();
        next.enable_chat(&id, snapshot)?;
        account.save(next)
    }

    fn disable(&self, user: u64, channel: u64) -> Result<()> {
        if self.user()? != user { return Err("The signed-in account changed"); }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        if let Some(c) = next.conversations.get_mut(&channel.to_string()) {
            c.enabled = false;
            c.review_required = None;
            c.paused = false;
            c.updated_at = pcem::now();
            account.save(next)?;
        }
        self.messaging
            .set_protected(user, channel, false)
            .map_err(|_| "ProtonnCord could not turn this conversation's protection off")
    }

    pub(crate) fn fingerprint(&self) -> Result<String> {
        let user = self.user()?;
        let mut slot = self.lock();
        let public = self
            .open(&mut slot, user)?
            .state
            .identity
            .public(&user.to_string())
            .map_err(|_| "Your key could not be read")?;
        pcem::display_fingerprint(&public.fingerprint).map_err(|_| "Your key could not be read")
    }

    /// Trusts the key whose fingerprint the clicked Verify button showed.
    fn verify_peer(&self, user: u64, channel: u64, peer_id: &str, shown: &str) -> Result<()> {
        let snapshot = self.snapshot(user, channel)?;
        if self.user()? != user { return Err("The signed-in account changed"); }
        if !snapshot.participant_user_ids.iter().any(|id| id == peer_id) {
            return Err("That user is not in this conversation");
        }
        // A key card's row: its announcement may be older than what the
        // conversation's menu looks at.
        let row = self
            .announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .find(user, channel, peer_id, shown);
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        if let Some((message, text)) = row
            && let Ok((identity, announced_at)) = pcem::verify_announcement(&text, peer_id)
        {
            next.observe_announcement(identity, announced_at, keycard::posted_at(message), pcem::now());
        }
        verify_shown(&mut next, peer_id, shown)?;
        next.key_verified(peer_id);
        account.save(next)?;
        drop(slot);
        let _ = self.messaging.invalidate_projections();
        Ok(())
    }

    fn toggle_recipient(&self, user: u64, channel: u64, peer_id: &str, include: bool) -> Result<()> {
        let snapshot = self.snapshot(user, channel)?;
        if self.user()? != user { return Err("The signed-in account changed"); }
        if !snapshot.participant_user_ids.iter().any(|id| id == peer_id) {
            return Err("That user is not in this conversation");
        }
        let cid = channel.to_string();
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.change_recipient(&cid, snapshot, peer_id, include)?;
        account.save(next)?;
        Ok(())
    }

    /// Shares `user`'s key in `channel`, as `user`: posted by anyone else it
    /// is nobody's key.
    fn post_announcement(&self, user: u64, channel: u64) -> Result<()> {
        let local = user.to_string();
        let key = |account: &Account| account.state.identity.public(&local).map(|own| own.fingerprint).ok();
        let (announcement, posted) = {
            let mut slot = self.lock();
            let account = self.open(&mut slot, user)?;
            let announcement =
                pcem::announce(&account.state.identity, &local).map_err(|_| "Your key could not be read")?;
            (announcement, key(account))
        };
        self.messaging
            .post_as(user, channel, &announcement)
            .map_err(|_| "Discord did not take your key. Try again")?;
        let mut slot = self.lock();
        // A key that replaced this one meanwhile is still to be shared.
        if let Some(account) = slot.as_mut().filter(|account| account.user == user && key(account) == posted) {
            self.set_lacking(channel, false);
            let mut next = account.state.clone();
            if next.own_key_shared(&channel.to_string()) {
                account.save(next)?;
            }
        }
        Ok(())
    }

    fn refresh_channel_meta(&self, user: u64, channel: u64) -> Result<()> {
        let json = self
            .messaging
            .channel_info_as(user, channel)
            .map_err(|_| NO_MEMBERS)?;
        let info: DiscordChannel =
            serde_json::from_str(&json).map_err(|_| NO_MEMBERS)?;
        let group = match info.kind {
            1 => false,
            3 => true,
            _ => return Err("Not a DM or group DM"),
        };
        let mut participants: Vec<Participant> = info
            .recipients
            .into_iter()
            .map(|r| {
                let name = match (r.global_name.as_deref(), r.username.as_deref()) {
                    (Some(g), Some(u)) if !g.is_empty() && !g.eq_ignore_ascii_case(u) => {
                        format!("{g} (@{u})")
                    }
                    (Some(g), _) if !g.is_empty() => g.to_owned(),
                    (_, Some(u)) if !u.is_empty() => format!("@{u}"),
                    _ => r.id.clone(),
                };
                Participant { id: r.id, name }
            })
            .collect();
        participants.sort_by(|a, b| a.id.cmp(&b.id));
        let snapshot = roster(user, group, participants.iter().map(|p| p.id.clone()).collect())?;
        if self.user()? != user {
            return Err(NO_MEMBERS);
        }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let id = channel.to_string();
        if account.state.conversations.get(&id).is_some_and(|c| c.protected() && c.snapshot != snapshot) {
            let mut next = account.state.clone();
            if next.follow_members(&id, snapshot) {
                account.save_restrictions(next)?;
            }
        }
        // Publish under the same account lock as the roster update. An
        // account switch must not inherit a late response's participant names.
        let mut channels = self.channels.lock().unwrap_or_else(PoisonError::into_inner);
        channels.insert(channel, ChannelMeta {
            name: info.name.filter(|n| !n.trim().is_empty()),
            group,
            participants,
        });
        Ok(())
    }

    fn setup_onekey(&self, user: u64) -> Result<()> {
        let secret = onekey::cipher(self.devices, &pcem::onekey_profile_input())?;
        let (_, _, root) = pcem::onekey_vault_key(&secret);
        let now = pcem::now();
        let local = user.to_string();
        let replacement = pcem::Identity::from_onekey(&root, &local, now)
            .map_err(|_| "The OneKey gave no key for this account")?;
        if self.user()? != user {
            return Err("The signed-in account changed during OneKey setup");
        }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.replace_identity(replacement, &local, now)
            .map_err(|_| "The OneKey's key could not be used")?;
        next.shared_identity = true;
        account.save(next)?;
        drop(slot);
        self.lacking.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let _ = self.messaging.invalidate_projections();
        Ok(())
    }

    fn import(&self, user: u64) -> Result<()> {
        let local = user.to_string();
        let imported = self.old_vault(|outside| vault::import(&local, outside))?;
        if self.user()? != user {
            return Err("The signed-in account changed during vault import");
        }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.merge_import(imported, &local)?;
        self.protect(user, &next)?;
        account.save(next)?;
        account.legacy_status = LegacyVaultStatus::NotFound;
        drop(slot);
        self.lacking.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let _ = self.messaging.invalidate_projections();
        Ok(())
    }

    fn finish_send(
        &self,
        destination: &Destination,
        seal: impl FnOnce(&mut Account, Option<Snapshot>) -> Result<String>,
    ) -> Result<String> {
        let Destination { user, channel, .. } = *destination;
        // A slow Discord request must not prevent a key change from
        // being recorded. Recheck the selection under the send lock.
        let members = if destination.chat.snapshot.kind == Kind::GroupDm {
            Some(self.snapshot(user, channel)?)
        } else {
            None
        };
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        destination.check(account)?;
        seal(account, members)
    }

    fn seal(&self, destination: &Destination, text: &str) -> Result<String> {
        let id = destination.channel.to_string();
        self.finish_send(destination, |account, members| {
            account.seal_composer_text(&id, text, || members.ok_or(NO_MEMBERS))
        })
    }

    /// Fetches Discord attachment metadata for `(channel, message_id)` using
    /// the per-channel metadata cache and coalescing concurrent workers.
    fn fetch_attachments_cached(
        &self,
        epoch: u64,
        channel: u64,
        message_id: u64,
        force_refresh: bool,
    ) -> Option<Vec<reader::RemoteFile>> {
        // Coalesce concurrent projection workers hitting the same channel so
        // opening a conversation with N encrypted attachments makes a single
        // Discord API request instead of N.
        let (leader, gate) = {
            let mut cache = self
                .attachment_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if cache.epoch != epoch { return None; }
            if !force_refresh && let Some(cached) = cache.get(channel, message_id) {
                return Some(cached);
            }
            if let Some(existing) = cache.in_flight.get(&channel).cloned() {
                (false, existing)
            } else {
                let gate = Arc::new((Mutex::new(false), Condvar::new()));
                cache.in_flight.insert(channel, gate.clone());
                (true, gate)
            }
        };
        if !leader {
            let (done_lock, cvar) = &*gate;
            let mut done = done_lock.lock().unwrap_or_else(PoisonError::into_inner);
            while !*done {
                done = cvar.wait(done).unwrap_or_else(PoisonError::into_inner);
            }
            drop(done);
            let cache = self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner);
            if cache.epoch != epoch { return None; }
            if !force_refresh && let Some(cached) = cache.get(channel, message_id) {
                return Some(cached);
            }
            drop(cache);
            return self.fetch_attachments_targeted(epoch, channel, message_id);
        }

        struct FlightGuard<'a> {
            cache: &'a Mutex<AttachmentMetaCache>,
            channel: u64,
            gate: Arc<(Mutex<bool>, Condvar)>,
        }
        impl Drop for FlightGuard<'_> {
            fn drop(&mut self) {
                let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
                if cache.in_flight.get(&self.channel).is_some_and(|gate| Arc::ptr_eq(gate, &self.gate)) {
                    cache.in_flight.remove(&self.channel);
                }
                drop(cache);
                let (done_lock, cvar) = &*self.gate;
                *done_lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                cvar.notify_all();
            }
        }
        let guard = FlightGuard {
            cache: &self.attachment_cache,
            channel,
            gate,
        };

        let needs_latest = !force_refresh
            && self
                .attachment_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .needs_latest(channel);
        if needs_latest
            && let Ok(json) = self.messaging.fetch(channel, 0)
            && let Ok(rows) = serde_json::from_str::<Vec<DiscordMessage>>(&json)
        {
            let mut cache = self
                .attachment_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if cache.epoch != epoch { return None; }
            cache.insert_messages(channel, &rows, true);
            if let Some(found) = cache.get(channel, message_id) {
                return Some(found);
            }
        }
        // The page others wait for is in: this message's own lookup is not
        // theirs to wait for.
        drop(guard);
        self.fetch_attachments_targeted(epoch, channel, message_id)
    }

    fn fetch_attachments_targeted(
        &self,
        epoch: u64,
        channel: u64,
        message_id: u64,
    ) -> Option<Vec<reader::RemoteFile>> {
        let json = self
            .messaging
            .fetch(channel, message_id.saturating_sub(1))
            .ok()?;
        let rows: Vec<DiscordMessage> = serde_json::from_str(&json).ok()?;
        let mut cache = self
            .attachment_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cache.epoch != epoch { return None; }
        cache.insert_messages(channel, &rows, false);
        let mid = message_id.to_string();
        rows.into_iter()
            .find(|row| row.id == mid)
            .map(|row| row.attachments)
    }

    /// Background projector called by the host's native message row hook.
    /// Authenticates `envelope_str`, downloads & decrypts any PCAF attachments
    /// into the host's loopback media server, and returns JSON consumed by
    /// `projection.rs` (`{ text, attachments, replace_attachments }`). An
    /// envelope that is not the row's own message gets a `row_only` warning.
    fn project_message(
        &self,
        channel: u64,
        message_id: u64,
        author_id: u64,
        envelope_str: &str,
    ) -> Option<String> {
        if channel == 0 || message_id == 0 || author_id == 0 {
            return None;
        }
        self.note_envelope(channel, message_id, envelope_str);
        let shown = self.user().ok();
        if let Some(user) = shown {
            self.follow(user);
        }
        if envelope_str.starts_with(pcem::ANNOUNCEMENT) {
            return self.project_announcement(shown?, channel, message_id, author_id, envelope_str);
        }
        let author = author_id.to_string();
        // Decrypt from the published keys so projection never queues behind a
        // history check or vault write; only the first use opens the vault.
        if let Some(user) = shown
            && self.keys.get(user).is_none()
        {
            let mut slot = self.lock();
            let _ = self.open(&mut slot, user);
        }
        let Some((user, plain)) = open_as_any(&self.keys, shown, channel, &author, message_id, envelope_str)
        else {
            return self.project_closed(shown?, channel, message_id, &author, envelope_str);
        };
        let plain = match plain {
            Row::Opened(plain) => plain,
            Row::Misplaced => return Some(toned_row_json(MISPLACED, None, 0, "danger")),
        };
        let row = self.project_opened(channel, message_id, &author, &plain)?;
        let previews = self.keys.get(user).is_some_and(|state| state.link_previews);
        Some(if previews { with_link_previews(row) } else { row })
    }

    /// The row of an envelope no account here can open: what it is, and why
    /// `shown` cannot read it. The host then need not ask about it again;
    /// None while the account's keys are not open, so it does.
    fn project_closed(&self, shown: u64, channel: u64, message_id: u64, author: &str, wire: &str) -> Option<String> {
        const MOST: usize = 256;
        let state = self.keys.get(shown)?;
        let why = state.closed(&shown.to_string(), &channel.to_string(), author, wire);
        let row = viewed_by(closed_row(why), shown);
        let mut closed = self.closed.lock().unwrap_or_else(PoisonError::into_inner);
        closed.insert((channel, message_id));
        while closed.len() > MOST {
            closed.pop_first();
        }
        Some(row)
    }

    /// The row of a message that opened as `plain`.
    fn project_opened(&self, channel: u64, message_id: u64, author: &str, plain: &str) -> Option<String> {
        let content = pcem::attachment::parse(plain).ok()?;
        let Some(bundle) = content.bundle else {
            let text = files::with_stickers(content.text, &content.stickers);
            return Some(row_json(&text, Some(&text), None, 0));
        };
        // Just sealed here by the sender: served from RAM, with no round trip.
        let local = self
            .recent_sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(channel, bundle.id(), bundle.root_hash())
            .filter(|files| files.len() == bundle.count());
        if let Some(mut local_files) = local {
            let text = match content.detached {
                Some(index) => {
                    let mut file = local_files.remove(index);
                    let (shown, all) = shown_text(forward::detached_text(&file)?);
                    if !all {
                        file.mime = WHOLE_TEXT_MIME.to_owned();
                        local_files.push(file);
                    }
                    shown
                }
                None => content.text,
            };
            let text = files::with_stickers(text, &content.stickers);
            return self.project_sent(channel, message_id, text, local_files);
        }
        // What the row's message has attached, as Phoenix holds it: nothing
        // is asked of Discord for a message that is on screen.
        let listed = self
            .messaging
            .attachments(channel, message_id)
            .ok()
            .and_then(|listed| serde_json::from_str::<Vec<reader::RemoteFile>>(&listed).ok());
        self.project_files(channel, message_id, author, content.text, &content.stickers, bundle, content.detached, listed)
    }

    /// A row of files the account just sent, from the copies kept in RAM.
    fn project_sent(&self, channel: u64, message_id: u64, text: String, local_files: Vec<pcem::attachment::OpenFile>) -> Option<String> {
        let mut attachments_json = Vec::new();
        for (idx, file) in local_files.into_iter().enumerate() {
            let att_id = message_id.wrapping_add(idx as u64 + 1).max(1);
            let mime = effective_mime(&file.mime, &file.name, &file.data);
            let url = self
                .messaging
                .serve_media(channel, message_id, idx, &file.name, &mime, &file.data)
                .ok()?;
            let dims = file.width.zip(file.height).or_else(|| {
                if mime.starts_with("image/") {
                    pcem::attachment::encoded_image_dimensions(&file.data)
                } else if mime.starts_with("video/") {
                    video_dimensions(&file.data).or(Some((1280, 720)))
                } else {
                    None
                }
            });
            let mut obj = serde_json::Map::new();
            obj.insert("id".into(), serde_json::Value::String(att_id.to_string()));
            obj.insert("filename".into(), serde_json::Value::String(file.name));
            obj.insert("size".into(), serde_json::Value::from(file.data.len()));
            obj.insert("url".into(), serde_json::Value::String(url.clone()));
            obj.insert("proxy_url".into(), serde_json::Value::String(url));
            obj.insert("content_type".into(), serde_json::Value::String(mime.clone()));
            obj.insert("original_content_type".into(), serde_json::Value::String(mime));
            obj.insert("flags".into(), serde_json::Value::from(if file.spoiler { 8u32 } else { 0u32 }));
            obj.insert("content_scan_version".into(), serde_json::Value::from(LOCAL_CONTENT_SCAN_VERSION));
            if let Some((w, h)) = dims {
                obj.insert("width".into(), serde_json::Value::from(w));
                obj.insert("height".into(), serde_json::Value::from(h));
            }
            if let Some(duration) = file.duration {
                obj.insert("duration_secs".into(), serde_json::Value::from(duration));
            }
            if let Some(waveform) = file.waveform {
                obj.insert("waveform".into(), serde_json::Value::String(waveform));
            }
            if let Some(description) = file.description {
                obj.insert("description".into(), serde_json::Value::String(description));
            }
            attachments_json.push(serde_json::Value::Object(obj));
        }
        let voice_flag = if attachments_json.len() == 1
            && attachments_json[0].get("duration_secs").is_some()
            && attachments_json[0].get("waveform").is_some()
        {
            1u32 << 13
        } else {
            0u32
        };
        Some(row_json(&text, Some(&text), Some(attachments_json), voice_flag))
    }

    /// Avoid downloading or sealing a file for a known blocked chat. seal_body
    /// checks again after the work, under the same lock as the counter write.
    ///
    /// `user` is the account whose request the message goes out with, so it
    /// is sealed as theirs even if Phoenix shows another by now.
    fn check_destination(&self, user: u64, channel: u64) -> Result<Destination> {
        self.settle(user, channel)?;
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let id = channel.to_string();
        if account.write_failed || account.state.channel_status(&id) != ChannelStatus::On {
            // Asked about a conversation `user` does not encrypt: another
            // account signed in here does, and nothing readable leaves.
            let elsewhere = !account.protects(&id) && self.messaging.is_protected(user, channel) == Ok(false);
            return Err(if elsewhere { ENCRYPTED_ELSEWHERE } else { account.blocked_reason(&id) });
        }
        Ok(Destination { user, channel, chat: account.state.conversations[&id].clone() })
    }

    /// Seals a message the user sends with attachments from Phoenix's
    /// composer: its text and files become one PCAF bundle whose descriptor
    /// is the PCEM body, as the old client sends them. A text that does not
    /// fit in the envelope is one more file of the bundle, and so is that of
    /// a message without files, which `encrypt` leaves to this. Both clients
    /// show it as the message's text.
    fn seal_files(&self, destination: &Destination, text: &str, files: &[FileToSeal]) -> Result<SealedFiles> {
        self.seal_with_files(destination, text, files, |bundle| self.seal_bundle(destination, text, bundle))
    }

    /// `text` and `files` as one bundle, whose envelope `seal` makes.
    fn seal_with_files(
        &self,
        destination: &Destination,
        text: &str,
        files: &[FileToSeal],
        seal: impl Fn(&prepared::Bundle) -> Result<String>,
    ) -> Result<SealedFiles> {
        let (user, channel) = (destination.user, destination.channel);
        let sealed = |(bundle, files)| {
            let envelope = seal(&bundle)?;
            self.keep_sent(channel, bundle);
            Ok(SealedFiles { envelope, files })
        };
        if !files.is_empty() && text.encode_utf16().count() <= pcem::MAX_TEXT {
            match sealed(prepared::Bundle::seal(user, channel, text, files)?) {
                Err(TOO_LONG) => {}
                result => return result,
            }
        }
        if files.len() >= pcem::attachment::MAX_FILES {
            return Err("This text needs a file of its own, and a message holds 10. Shorten it or remove a file");
        }
        sealed(prepared::Bundle::seal_detached(user, channel, text, files)?)
    }

    fn encrypt(&self, user: u64, channel: u64, message: &str) -> Option<String> {
        match self.check_destination(user, channel).and_then(|target| self.seal(&target, message)) {
            // The host asks the file sealer next.
            Err(TOO_LONG) if self.seals_files.load(Ordering::Acquire) => None,
            result => self.sent(user, channel, result),
        }
    }

    /// The text Phoenix's message editor starts with for `envelope`, which
    /// the account's own message `message` of `channel` holds. It runs on
    /// Phoenix's UI thread, so it reads the published keys and never takes
    /// the account lock. `None` leaves the envelope in the editor.
    fn editable(&self, user: u64, channel: u64, message: u64, envelope: &str) -> Option<String> {
        let state = self.keys.get(user)?;
        let content = editable_content(&state, &user.to_string(), &channel.to_string(), message, envelope)?;
        let text = match (content.detached, &content.bundle) {
            (None, _) => content.text,
            // Known once its row was drawn, or since it was sent.
            (Some(_), Some(bundle)) => {
                self.long_texts.lock().unwrap_or_else(PoisonError::into_inner).get(bundle.root_hash())?
            }
            (Some(_), None) => return None,
        };
        let shared = self.this.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let envelope = envelope.to_owned();
        let _ = std::thread::Builder::new().name("secure-messaging-edit".into()).spawn(move || {
            if let Some(shared) = shared.upgrade() {
                shared.expect_edit(user, channel, message, &envelope);
            }
        });
        Some(text)
    }

    /// Looks up what saving an edit of `message` needs of Discord, while the
    /// user is still editing it: the server's copy, if it holds `envelope`
    /// as the editor does, and who is in the group.
    fn expect_edit(&self, user: u64, channel: u64, message: u64, envelope: &str) {
        let editing = |found| *self.editing.lock().unwrap_or_else(PoisonError::into_inner) = found;
        editing(None);
        let found = self.server_copy(channel, message).filter(|copy| copy.content == envelope);
        editing(found.map(|message| Editing { user, channel, message, at: Instant::now() }));
        let group = self.lock().as_ref().filter(|account| account.user == user).is_some_and(|account| {
            let chat = account.state.conversations.get(&channel.to_string());
            chat.is_some_and(|chat| chat.snapshot.kind == Kind::GroupDm)
        });
        if group {
            // The host keeps the answer until the group changes.
            let _ = self.snapshot(user, channel);
        }
    }

    /// Message `message` of `channel` as Discord has it now.
    fn server_copy(&self, channel: u64, message: u64) -> Option<DiscordMessage> {
        let page = self.messaging.fetch(channel, message.checked_sub(1)?).ok()?;
        let rows: Vec<DiscordMessage> = serde_json::from_str(&page).ok()?;
        let id = message.to_string();
        rows.into_iter().find(|row| row.id == id)
    }

    /// The server's copy of a message whose editor just opened, if it was
    /// looked up then and the message has not changed since. Used once.
    fn expected_edit(&self, user: u64, channel: u64, message: u64) -> Option<DiscordMessage> {
        let editing = self.editing.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        ((editing.user, editing.channel) == (user, channel)
            && editing.message.id == message.to_string()
            && editing.at.elapsed() < EDITING_FOR)
            .then_some(editing.message)
    }

    /// A row of `message` holds `envelope`: a copy of the message looked up
    /// for its editor that holds another is not the message any more.
    fn note_envelope(&self, channel: u64, message: u64, envelope: &str) {
        let mut editing = self.editing.lock().unwrap_or_else(PoisonError::into_inner);
        if editing.as_ref().is_some_and(|editing| {
            editing.channel == channel && editing.message.id == message.to_string() && editing.message.content != envelope
        }) {
            *editing = None;
        }
    }

    /// The envelope that replaces message `message` of `channel` when the user
    /// saves `text` in Phoenix's message editor.
    fn edit(&self, user: u64, channel: u64, message: u64, text: &str) -> Option<String> {
        match self.seal_edit(user, channel, message, text) {
            // The host asks for it with other files next.
            Err(TOO_LONG | LONG_TEXT) if self.reseals_edits.load(Ordering::Acquire) => None,
            result => self.sent(user, channel, result),
        }
    }

    /// The message being edited as the server has it, which decides what is
    /// being edited: the files it holds and the counter a peer has already
    /// seen for it.
    fn original(&self, user: u64, channel: u64, message: u64) -> Result<DiscordMessage> {
        self.expected_edit(user, channel, message)
            .or_else(|| self.server_copy(channel, message))
            .ok_or("The message being edited could not be loaded")
    }

    fn seal_edit(&self, user: u64, channel: u64, message: u64, text: &str) -> Result<String> {
        let destination = self.check_destination(user, channel)?;
        let original = self.original(user, channel, message)?;
        let sealed = self.finish_send(&destination, |account, members| {
            account.seal_edit(&channel.to_string(), &original, text, || members.ok_or(NO_MEMBERS))
        });
        if let Err(TOO_LONG | LONG_TEXT) = sealed {
            // `reseal_edit` is asked at once.
            let editing = Editing { user, channel, message: original, at: Instant::now() };
            *self.editing.lock().unwrap_or_else(PoisonError::into_inner) = Some(editing);
        }
        sealed
    }

    /// The edit of a message whose text was too long for its envelope or is
    /// now: the message is sealed anew, with the text in the envelope if it
    /// fits there and in a file otherwise. Each file of a bundle is bound to
    /// how many there are, so the message's own are sealed again too.
    fn reseal_edit(&self, user: u64, channel: u64, message: u64, text: &str) -> Result<SealedFiles> {
        let destination = self.check_destination(user, channel)?;
        let original = self.original(user, channel, message)?;
        let seal = |body: &str| {
            self.finish_send(&destination, |account, members| {
                account.reseal_edit(&channel.to_string(), &original, text, body, || members.ok_or(NO_MEMBERS))
            })
        };
        let files = self.files_of(user, channel, &original)?;
        if files.is_empty() {
            match seal(&zeroize::Zeroizing::new(pcem::attachment::escape_text(text))) {
                Err(TOO_LONG) => {}
                sealed => return sealed.map(|envelope| SealedFiles { envelope, files: Vec::new() }),
            }
        }
        let files: Vec<FileToSeal> = files.iter().map(forward::Copied::to_seal).collect();
        self.seal_with_files(&destination, text, &files, |bundle| seal(&bundle.body))
    }

    /// Follows the account that is signed in, and the open lock menu's
    /// conversation: a key that is shared or members that change show in the
    /// menu by themselves. Nothing is asked of Discord while none is open.
    fn poll(&self) {
        let focus = self.focus();
        if self.polls.fetch_add(1, Ordering::Relaxed) % 2 == 1 && focus.is_none() && !self.switched() {
            return;
        }
        let ready = self.user().and_then(|user| {
            let mut slot = self.lock();
            let account = self.open(&mut slot, user)?;
            if account.write_failed {
                // Written as soon as the disk takes it, which lets sending
                // go on.
                let _ = account.save_restrictions(account.state.clone());
            }
            Ok(user)
        });
        self.publish_readiness(ready);
        match (ready, self.focus()) {
            (Ok(user), Some(channel)) => self.refresh_menu(user, channel),
            (Err(_), Some(channel)) => self.publish_composer_menu(channel),
            (_, None) => self.publish_composer(),
        }
    }

    /// Whether Phoenix shows another account than the open one.
    fn switched(&self) -> bool {
        self.user().is_ok_and(|user| self.lock().as_ref().is_some_and(|account| account.user != user))
    }

    /// Opens `user`, whom Phoenix shows, if another account is open: the rows
    /// of an account just switched to are asked about before the poll looks,
    /// and its locks show at once. Rows never wait for the account lock; the
    /// poll does.
    fn follow(&self, user: u64) {
        let Ok(mut slot) = self.account.try_lock() else { return };
        if slot.as_ref().is_none_or(|account| account.user == user) || self.open(&mut slot, user).is_err() {
            return;
        }
        drop(slot);
        self.publish_readiness(Ok(user));
        self.publish_composer();
    }

    fn refresh_channel_history(&self, user: u64, channel: u64, channel_id: &str, local: &str) {
        let ticket = {
            let mut slot = self.lock();
            let Some(account) = slot.as_mut().filter(|account| account.user == user) else { return };
            let Some(ticket) = account.pending_history.start(channel) else { return };
            ticket
        };
        // Until Discord says otherwise, they may lack the account's key.
        let unknown = || {
            if self.lacking(channel).is_none() {
                self.set_lacking(channel, true);
            }
        };
        use sha2::{Digest, Sha256};
        let raw = self.messaging.fetch(channel, 0).ok();
        let digest: [u8; 32] = Sha256::digest(raw.as_deref().unwrap_or_default().as_bytes()).into();
        let messages = reader::fetch_page(|_| raw);
        let same_user = self.user() == Ok(user);
        let focused = self.focus() == Some(channel);
        let mut slot = self.lock();
        let Some(account) = slot.as_mut().filter(|account| account.user == user) else { return };
        if !account.pending_history.finish(channel, &ticket) || !same_user {
            return;
        }
        let Some(messages) = messages else {
            account.pending_history.verified = None;
            return unknown();
        };
        let known_participants = {
            let channels = self.channels.lock().unwrap_or_else(PoisonError::into_inner);
            account.state.history_participants(channel_id, channels.get(&channel))
        };
        let Some(known_participants) = known_participants else { return unknown() };
        if focused
            && !account.write_failed
            && self.lacking(channel).is_some()
            && account.pending_history.unchanged(channel, &digest, &known_participants)
        {
            return;
        }
        let posted = own_key_posted(&account.state, local, &messages);
        self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner)
            .insert_messages(channel, &messages, true);
        let mut next = account.state.clone();
        let (changed, accepted) =
            reader::accept_history(&mut next, local, channel_id, &known_participants, messages);
        // A replacement announcement changes what open_message will trust.
        // Retire even cached rows and in-flight projections on that transition.
        let trust_changed = next.trusted_peers.iter().any(|(id, peer)| {
            peer.key_changed && account.state.trusted_peers.get(id).is_some_and(|old| !old.key_changed)
        });
        let saved = !(changed || account.write_failed) || account.save_restrictions(next).is_ok();
        if focused {
            let current = &account.state;
            self.set_lacking(channel, !posted && !all_have_key(current, local, channel_id, &known_participants, &accepted));
        }
        if focused && saved {
            account.pending_history.verified = Some((channel, digest, known_participants, Instant::now()));
        }
        drop(slot);
        if trust_changed {
            let _ = self.messaging.invalidate_projections();
        }
    }

    /// What a message of `user`'s in `channel` came to. Why it was not sent
    /// is said on the lock and in its menu until one is, or it was read.
    fn sent<T>(&self, user: u64, channel: u64, result: Result<T>) -> Option<T> {
        // What the conversation itself waits for is on the lock and in the
        // menu for as long as it does, and no longer.
        let waits = result.as_ref().err().is_some_and(|reason| {
            let id = channel.to_string();
            self.lock().as_ref().filter(|account| account.user == user).is_some_and(|account| {
                account.protects(&id)
                    && account.state.channel_status(&id) != ChannelStatus::On
                    && account.state.blocked_reason(&id) == *reason
            })
        });
        let mut notices = self.notices.lock().unwrap_or_else(PoisonError::into_inner);
        let said = notices.get(user, channel).is_some_and(|notice| notice.refused);
        match &result {
            Ok(_) if !said => return result.ok(),
            Ok(_) => notices.set(user, channel, "", false),
            Err(reason) => {
                self.host.log(LogLevel::WARN, reason);
                notices.set(user, channel, if waits { "" } else { *reason }, true);
            }
        }
        drop(notices);
        self.publish_composer();
        self.publish_composer_menu(channel);
        result.ok()
    }
}

#[derive(Deserialize)]
struct DiscordRecipient {
    id: String,
    username: Option<String>,
    global_name: Option<String>,
}

#[derive(Deserialize)]
struct DiscordChannel {
    #[serde(rename = "type")]
    kind: u64,
    name: Option<String>,
    #[serde(default)]
    recipients: Vec<DiscordRecipient>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
struct DiscordAuthor {
    id: String,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
struct DiscordMessage {
    #[serde(default)]
    attachments: Vec<reader::RemoteFile>,
    channel_id: Option<String>,
    id: String,
    author: DiscordAuthor,
    content: String,
    edited_timestamp: Option<String>,
}

impl DiscordMessage {
    fn incoming<'a>(&'a self, channel: &'a str) -> Option<Incoming<'a>> {
        if self.channel_id.as_deref().is_some_and(|cid| cid != channel)
            || !pcem::snowflake(&self.id)
            || !pcem::snowflake(&self.author.id)
        {
            return None;
        }
        let created = (self.id.parse::<u64>().ok()? >> 22) + 1_420_070_400_000;
        let edited = if let Some(value) = &self.edited_timestamp {
            use time::{OffsetDateTime, format_description::well_known::Rfc3339};
            let value = OffsetDateTime::parse(value, &Rfc3339)
                .ok()?
                .unix_timestamp_nanos()
                / 1_000_000;
            Some(u64::try_from(value).ok()?)
        } else {
            None
        };
        if !pcem::timestamp(created)
            || edited.is_some_and(|value| !pcem::timestamp(value) || value < created)
        {
            return None;
        }
        Some(Incoming {
            channel,
            author: &self.author.id,
            message: &self.id,
            content: &self.content,
            created,
            edited,
        })
    }
}

/// Whether everyone an edit of `envelope` would be sealed for could read it
/// already. An edit carries the message's attachment keys, so it must never
/// reach someone who was selected only later.
fn already_readable(state: &State, channel: &str, envelope: &pcem::Envelope) -> bool {
    state.conversations.get(channel).is_some_and(|chat| {
        chat.selected_recipients.iter().all(|peer| envelope.recipient_ids().any(|id| id == peer.user_id))
    })
}

/// The text of `local`'s own message `message` of `channel`, which holds
/// envelope `wire`, as the user wrote it: without the placeholders its files
/// and stickers are drawn with. None for a message `Account::seal_edit` would
/// refuse to change, so the editor never offers text that cannot be saved.
#[cfg(test)]
fn editable_text(state: &State, local: &str, channel: &str, message: u64, wire: &str) -> Option<String> {
    editable_content(state, local, channel, message, wire)
        .filter(|content| content.detached.is_none())
        .map(|content| content.text)
}

/// As `editable_text`, of a message whose text may be in a file, which an
/// edit replaces with the rest of its bundle.
fn editable_content(
    state: &State,
    local: &str,
    channel: &str,
    message: u64,
    wire: &str,
) -> Option<pcem::attachment::Content> {
    let envelope = state.parse(wire, channel, local).ok()?;
    if envelope.counter() >= MOBILE_COUNTERS || state.next_counter().ok()? <= envelope.counter() {
        return None;
    }
    let id = message.to_string();
    let mut input = Incoming {
        channel,
        author: local,
        message: &id,
        content: wire,
        created: (message >> 22) + 1_420_070_400_000,
        edited: None,
    };
    if state.live_conflict(message, &envelope) || !state.check_row(&mut input, &envelope) {
        return None;
    }
    let plain = state.open_message(local, &input, &envelope).ok()?;
    let content = pcem::attachment::parse(&plain).ok()?;
    (content.detached.is_none() || content.stickers.is_empty()).then_some(content)
}

/// The most of a detached message text drawn in chat: a row is laid out
/// whole on the UI thread. A longer text is on its message as a file too.
const MAX_SHOWN_TEXT: usize = 48 * 1024;
/// What that file is drawn as: Phoenix previews plain text.
const WHOLE_TEXT_MIME: &str = "text/plain";

/// What a row draws of the text `full`, and whether that is all of it.
fn shown_text(full: &str) -> (String, bool) {
    if full.len() <= MAX_SHOWN_TEXT {
        return (full.to_owned(), true);
    }
    (format!("{}…", &full[..full.floor_char_boundary(MAX_SHOWN_TEXT)]), false)
}

/// A markdown preview has no reliable author, channel or message ID. It may
/// show a label, never the contents of a matching envelope from another row.
fn inline_label(wire: &str) -> Option<String> {
    if !pcem::is_wire(wire) {
        return None;
    }
    Some(if wire.starts_with(pcem::ANNOUNCEMENT) {
        "🔑 Shared a key"
    } else {
        "🔒 Encrypted message"
    }.to_owned())
}

/// `row` with its links' previews asked for: the host sends the links in
/// its text to Discord's link preview service.
fn with_link_previews(row: String) -> String {
    with_field(row, "link_previews", serde_json::Value::Bool(true))
}

/// `row` as `user`'s own view: it reads otherwise to another account signed
/// in here, so the host asks again when Phoenix shows that one.
fn viewed_by(row: String, user: u64) -> String {
    with_field(row, "account", serde_json::Value::String(user.to_string()))
}

fn with_field(row: String, name: &str, value: serde_json::Value) -> String {
    match serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&row) {
        Ok(mut fields) => {
            fields.insert(name.into(), value);
            serde_json::Value::Object(fields).to_string()
        }
        Err(_) => row,
    }
}

/// Keep all decrypted content scoped to its authenticated row, including
/// captions, detached text and files. An empty replacement clears the PCAF.
/// The row is drawn in the green band of an opened encrypted message.
/// `quote` is the message's own text, shown where that very message is
/// quoted (a reply's header, Copy Text): none while it is not known, and
/// never a status line such as "Decrypting attachments…".
fn row_json(text: &str, quote: Option<&str>, files: Option<Vec<serde_json::Value>>, flags: u32) -> String {
    let mut row = toned_row(text, files, flags, "secure");
    if let Some(quote) = quote.filter(|quote| !quote.is_empty()) {
        row["quote"] = serde_json::Value::String(quote.to_owned());
    }
    row.to_string()
}

/// As `row_json`, in band `tone`: `secure`, `warning` or `danger`.
fn toned_row_json(text: &str, files: Option<Vec<serde_json::Value>>, flags: u32, tone: &str) -> String {
    toned_row(text, files, flags, tone).to_string()
}

fn toned_row(text: &str, files: Option<Vec<serde_json::Value>>, flags: u32, tone: &str) -> serde_json::Value {
    serde_json::json!({
        "text": text,
        "row_only": true,
        "replace_attachments": files.is_some(),
        "attachments": files.unwrap_or_default(),
        "flags": flags,
        "tone": tone,
    })
}

/// Whether the key `local` uses now is among `messages`.
fn own_key_posted(state: &State, local: &str, messages: &[DiscordMessage]) -> bool {
    let Ok(own) = state.identity.public(local) else { return false };
    messages
        .iter()
        .filter(|message| message.author.id == local && message.content.starts_with(pcem::ANNOUNCEMENT))
        .any(|message| {
            pcem::verify_announcement(&message.content, local).is_ok_and(|(key, _)| key.fingerprint == own.fingerprint)
        })
}

/// Whether each of `members` encrypted one of `opened`, messages of
/// `channel`, to the key the account uses now: they have it.
fn all_have_key(state: &State, local: &str, channel: &str, members: &[String], opened: &[DiscordMessage]) -> bool {
    members.iter().all(|id| {
        opened.iter().any(|message| {
            message.author.id == *id && state.sealed_to_current_key(local, channel, id, &message.content)
        })
    })
}

/// The row of an envelope that cannot be read, and why.
fn closed_row(why: state::Closed) -> String {
    use state::Closed;
    let why = match why {
        Closed::Damaged => "altered",
        Closed::OwnOtherKey => "sent with another key of yours",
        Closed::Unverified => "their key is not verified",
        Closed::UnknownKey => "their new key is not verified",
        Closed::NotForYou => "not for you",
        Closed::OtherKeyOfYours => "for another key of yours",
    };
    serde_json::json!({ "text": format!("🔒 Encrypted message · *{why}*"), "row_only": true }).to_string()
}

/// A conversation's members as Discord lists them to `user`, who is not
/// listed. A list with `user` in it was made for another account, and leaves
/// that one out: it is refused, so that nobody is quietly left out of what
/// is sealed.
fn roster(user: u64, group: bool, mut members: Vec<String>) -> Result<Snapshot> {
    members.sort_unstable();
    let snapshot = Snapshot {
        kind: if group { Kind::GroupDm } else { Kind::Dm },
        participant_user_ids: members,
    };
    if snapshot.valid(&user.to_string()) { Ok(snapshot) } else { Err(NO_MEMBERS) }
}

/// What a message row's envelope is to the account.
enum Row {
    /// The plaintext of the message the row's author posted there.
    Opened(zeroize::Zeroizing<String>),
    /// An envelope the account can open, but not as that message: a copy of
    /// one written by someone else or elsewhere, or one sealed with a key
    /// its owner had retired before posting it.
    Misplaced,
}

/// Shown on the row of a `Row::Misplaced` envelope, whose plaintext is not.
const MISPLACED: &str =
    "⚠️ An encrypted message copied from somewhere else";

/// Opens `wire` as message `message` posted by `author` in `channel` with
/// the keys of the account Phoenix shows, `shown`, or else of another
/// account signed in here: one in a group with it, or the one Phoenix shows
/// in fact while the host has yet to see it switch. A row only some account
/// can open as a copy is `Misplaced`; None if none can open it at all.
fn open_as_any(
    keys: &Keys,
    shown: Option<u64>,
    channel: u64,
    author: &str,
    message: u64,
    wire: &str,
) -> Option<(u64, Row)> {
    let mut users: Vec<u64> = shown.into_iter().collect();
    users.extend(keys.users().into_iter().filter(|&user| Some(user) != shown));
    let mut misplaced = None;
    for user in users {
        let Some(state) = keys.get(user) else { continue };
        match open_row(&state, &user.to_string(), channel, author, message, wire) {
            Some(Row::Opened(plain)) => return Some((user, Row::Opened(plain))),
            Some(Row::Misplaced) => misplaced = misplaced.or(Some(user)),
            None => {}
        }
    }
    misplaced.map(|user| (user, Row::Misplaced))
}

/// Opens `wire` as message `message` posted by `author` in `channel`. None
/// if the account cannot open it as anything.
fn open_row(state: &State, local: &str, channel: u64, author: &str, message: u64, wire: &str) -> Option<Row> {
    match open_exact_row(state, local, channel, author, message, wire) {
        Some((envelope, plain)) if state.claim_row(message, &envelope) => Some(Row::Opened(plain)),
        Some(_) => Some(Row::Misplaced),
        None => opens_elsewhere(state, local, channel, wire).then_some(Row::Misplaced),
    }
}

/// Authenticate just this message. Notifications use this path without the
/// row renderer's search for copies elsewhere or under another account.
fn open_exact_row(
    state: &State,
    local: &str,
    channel: u64,
    author: &str,
    message: u64,
    wire: &str,
) -> Option<(Arc<parsed::Parsed>, zeroize::Zeroizing<String>)> {
    let cid = channel.to_string();
    let id = message.to_string();
    let envelope = state.parse(wire, &cid, author).ok()?;
    let posted = (message >> 22) + 1_420_070_400_000;
    let mut input = Incoming {
        channel: &cid,
        author,
        message: &id,
        content: wire,
        created: if pcem::timestamp(posted) { posted } else { envelope.timestamp() },
        edited: None,
    };
    if !state.check_row(&mut input, &envelope) {
        return None;
    }
    let plain = state.open_message(local, &input, &envelope).ok()?;
    Some((envelope, plain))
}

/// Distinguish a misplaced copy from unknown ciphertext for the warning.
/// Never return plaintext found under a different author or channel.
fn opens_elsewhere(state: &State, local: &str, hint: u64, text: &str) -> bool {
    if !pcem::is_wire(text) || text.starts_with(pcem::ANNOUNCEMENT) { return false; }
    let hint = hint.to_string();
    // Legacy messages name their original context. Compact messages omit
    // it, but the key that signed them says who could have sent them.
    let (probe, senders, original) = if let Some(json) = text.strip_prefix("PCEM1:") {
        #[derive(Deserialize)]
        struct Context { c: String, s: String }
        let Ok(ctx) = serde_json::from_str::<Context>(json) else { return false };
        if ctx.c != hint && !state.conversations.contains_key(&ctx.c) { return false; }
        let Ok(probe) = state.parse(text, &ctx.c, &ctx.s) else { return false };
        (probe, vec![ctx.s], Some(ctx.c))
    } else {
        let Ok(probe) = state.parse(text, &hint, local) else { return false };
        let senders = state.senders(local, probe.fingerprint());
        (probe, senders, None)
    };
    let senders: Vec<_> = senders
        .into_iter()
        .filter_map(|author| state.key_of(local, &author, probe.fingerprint()).map(|key| (author, key)))
        .collect();
    let channels = std::iter::once(&hint).chain(state.conversations.keys().filter(|c| **c != hint));
    for channel in channels.filter(|c| original.as_ref().is_none_or(|id| id == *c)) {
        for (author, key) in &senders {
            if !probe.signed_in(channel, author, key) {
                continue;
            }
            // It was written here, and so nowhere else: a message sealed
            // for others is known by its own place, without a look at every
            // other conversation.
            let Ok(envelope) = state.parse(text, channel, author) else { return false };
            let input = Incoming {
                channel,
                author,
                message: "0",
                content: text,
                created: envelope.timestamp(),
                edited: None,
            };
            return state.open_message(local, &input, &envelope).is_ok();
        }
    }
    false
}

/// Parses display `(width, height)` from an MP4/MOV or WebM/MKV header.
fn video_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    pcem::attachment::encoded_video_dimensions(bytes)
}

/// Resolves the normalized lowercase MIME type for an attachment from declared
/// metadata, magic-byte sniffing, and filename extension fallback.
fn effective_mime(declared: &str, name: &str, bytes: &[u8]) -> String {
    let base = declared
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    // Older hosts sealed HEIF photos and M4A audio as MP4 video.
    if matches!(base.as_str(), "" | "application/octet-stream" | "binary/octet-stream" | "video/mp4")
        && let Some(mime) = pcem::attachment::iso_media_mime(bytes)
    {
        return mime.to_owned();
    }
    if !base.is_empty()
        && base != "application/octet-stream"
        && base != "binary/octet-stream"
    {
        return base;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png".to_owned();
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return "image/jpeg".to_owned();
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif".to_owned();
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp".to_owned();
    }
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        return "image/bmp".to_owned();
    }
    if bytes.starts_with(b"\x1a\x45\xdf\xa3") {
        return "video/webm".to_owned();
    }
    if bytes.starts_with(b"OggS") {
        return "audio/ogg".to_owned();
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return "audio/wav".to_owned();
    }
    if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xff && (bytes[1] & 0xe0) == 0xe0)
    {
        return "audio/mpeg".to_owned();
    }
    if bytes.starts_with(b"%PDF-") {
        return "application/pdf".to_owned();
    }
    mime_type(name).to_owned()
}

/// The MIME type recorded for a sent file, from its extension.
fn mime_type(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map_or("", |(_, e)| e).to_ascii_lowercase();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "mp4" | "m4v" => "video/mp4",
        "webm" | "mkv" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "txt" | "log" | "md" => "text/plain",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

fn mentions(text: &str, local: &str, recipients: &[pcem::PublicIdentity]) -> Vec<String> {
    text.split("<@")
        .skip(1)
        .filter_map(|tail| {
            let id = tail.split_once('>')?.0;
            let id = id.strip_prefix('!').unwrap_or(id);
            (pcem::snowflake(id) && (id == local || recipients.iter().any(|r| r.user_id == id)))
                .then(|| id.to_owned())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

// Leave room in the host's 200-byte row title for key status after the name.
fn menu_name(name: &str) -> String {
    let mut name: String = name.chars().filter(|c| !c.is_control()).collect();
    if name.len() > 140 {
        let mut end = 137;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
        name.push('…');
    }
    name
}

/// The name under the menu's title: the other person's, or the group's. A
/// group without one goes by its members, as Discord shows it.
fn menu_conversation_name(meta: &ChannelMeta) -> String {
    if !meta.group {
        return meta.participants.first().map(|peer| menu_name(&peer.name)).unwrap_or_default();
    }
    match &meta.name {
        Some(name) => menu_name(name),
        None => {
            // Without the handles, which tell two members apart in the list.
            let names: Vec<_> = meta.participants.iter().map(|p| p.name.split(" (@").next().unwrap_or(&p.name)).collect();
            menu_name(&names.join(", "))
        }
    }
}

/// How much of a fingerprint a Verify button's ID carries. The host caps
/// item IDs at 64 bytes; 192 bits still pin the key the row showed.
const VERIFY_TAG: usize = 32;

/// The ID of the button that verifies `peer`'s announced key `fingerprint`.
fn verify_id(peer: &str, fingerprint: &str) -> String {
    let tag = fingerprint.get(..VERIFY_TAG).unwrap_or(fingerprint);
    format!("verify:{peer}:{tag}")
}

/// The peer and fingerprint tag a Verify button's ID names.
fn verify_target(id: &str) -> Option<(&str, &str)> {
    let (peer, tag) = id.strip_prefix("verify:")?.split_once(':')?;
    (!peer.is_empty() && tag.len() == VERIFY_TAG).then_some((peer, tag))
}

/// Trusts `peer`'s announced key only if it is the one whose fingerprint
/// the clicked button showed. A newer announcement can replace the candidate
/// between the menu being drawn and the click; that key was never reviewed.
fn verify_shown(state: &mut State, peer: &str, shown: &str) -> Result<()> {
    let is_shown = |key: &str| shown.len() == VERIFY_TAG && key.starts_with(shown);
    if state.trusted_peers.get(peer).is_some_and(|known| !known.key_changed && is_shown(&known.identity.fingerprint)) {
        // The first of two clicks did it.
        return Ok(());
    }
    let expected = state
        .candidate(peer)
        .map(|c| c.identity.fingerprint.clone())
        .ok_or("Ask them to share their key again")?;
    if !is_shown(&expected) {
        return Err("They shared a newer key. Check that one");
    }
    state.verify(peer, &expected)
}

#[cfg(test)]
mod inline_tests {
    use super::*;

    #[test]
    fn a_row_asks_for_link_previews_only_when_its_account_wants_them() {
        let row = row_json("see https://example.org/a", None, None, 0);
        let plain: serde_json::Value = serde_json::from_str(&row).unwrap();
        assert!(plain.get("link_previews").is_none());
        let asked: serde_json::Value = serde_json::from_str(&with_link_previews(row)).unwrap();
        assert_eq!(asked["link_previews"], true);
        assert_eq!(asked["text"], plain["text"]);
        assert_eq!(asked["row_only"], true);
        assert_eq!(asked["tone"], "secure");
    }

    const ALICE: &str = "1100000000000000001";
    const BOB: &str = "1100000000000000002";
    const MALLORY: &str = "1100000000000000003";
    const CHANNEL: &str = "1200000000000000001";

    fn identity() -> pcem::Identity {
        pcem::Identity::generate(pcem::now()).unwrap()
    }

    #[test]
    fn previews_never_show_plaintext_and_projections_stay_on_their_row() {
        let alice = identity();
        let bob = identity().public(BOB).unwrap();
        let secret = "https://example.org/private?token=secret";
        let wire = pcem::encrypt(&alice, ALICE, CHANNEL, &[bob], secret, &[], pcem::now(), 1).unwrap();
        assert_eq!(inline_label(&wire).as_deref(), Some("🔒 Encrypted message"));
        assert_eq!(inline_label(&pcem::announce(&alice, ALICE).unwrap()).as_deref(),
            Some("🔑 Shared a key"));
        assert_eq!(inline_label("PCEK1:ordinary text"), None);
        assert_eq!(inline_label("PCEM3:ordinary text"), None);
        for files in [None, Some(vec![serde_json::json!({"filename": "a.txt"})])] {
            let raw = row_json(secret, Some(secret), files.clone(), 0);
            let row: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(row["text"], secret);
            assert_eq!(row["row_only"], true);
            // Quoted only where this very message is: the host's to keep.
            assert_eq!(row["quote"], secret);
            assert_eq!(row["replace_attachments"], files.is_some());
            assert_eq!(row["attachments"], serde_json::json!(files.unwrap_or_default()));
        }
    }

    #[test]
    fn a_row_shows_only_what_its_author_wrote_there() {
        let now = pcem::now();
        let mut state = State::new(identity());
        let snapshot = Snapshot { kind: Kind::Dm, participant_user_ids: vec![BOB.into()] };
        state.configure(CHANNEL, snapshot.clone(), &snapshot.participant_user_ids).unwrap();
        let bob = identity();
        let bob_public = bob.public(BOB).unwrap();
        state.observe_announcement(bob_public.clone(), now, now, now);
        state.verify(BOB, &bob_public.fingerprint).unwrap();
        let alice = state.identity.public(ALICE).unwrap();
        let channel: u64 = CHANNEL.parse().unwrap();
        let message = ((now - 1_420_070_400_000) << 22) | 1;
        let row = |channel, author, wire: &str| open_row(&state, ALICE, channel, author, message, wire);

        let from_bob = pcem::encrypt(&bob, BOB, CHANNEL, std::slice::from_ref(&alice), "hi alice", &[], now, 1).unwrap();
        assert!(matches!(row(channel, BOB, &from_bob), Some(Row::Opened(plain)) if plain.contains("hi alice")));
        // The same envelope pasted by someone else, by the account itself, or
        // into another conversation is not their message.
        assert!(matches!(row(channel, MALLORY, &from_bob), Some(Row::Misplaced)));
        assert!(matches!(row(channel, ALICE, &from_bob), Some(Row::Misplaced)));
        assert!(matches!(row(1300000000000000001, BOB, &from_bob), Some(Row::Misplaced)));

        let own = pcem::encrypt(&state.identity, ALICE, CHANNEL, &[bob_public], "hi bob", &[], now, 2).unwrap();
        assert!(matches!(row(channel, ALICE, &own), Some(Row::Opened(_))));
        assert!(matches!(row(channel, BOB, &own), Some(Row::Misplaced)));

        // What the account cannot open at all stays as Discord drew it.
        let mallory = identity();
        let forged = pcem::encrypt(&mallory, MALLORY, CHANNEL, &[alice], "trust me", &[], now, 1).unwrap();
        assert!(row(channel, MALLORY, &forged).is_none());
    }

    #[test]
    fn concurrent_rows_claim_one_message_even_before_history() {
        let now = pcem::now();
        let mut state = State::new(identity());
        let peer = identity().public(BOB).unwrap();
        state.observe_announcement(peer.clone(), now, now, now);
        state.verify(BOB, &peer.fingerprint).unwrap();
        state.enable_chat(CHANNEL, Snapshot { kind: Kind::Dm, participant_user_ids: vec![BOB.into()] }).unwrap();
        let wire = pcem::encrypt(&state.identity, ALICE, CHANNEL, &[peer], "test", &[], now, 1).unwrap();
        state.send_counter = 1;
        let channel = CHANNEL.parse().unwrap();
        let first = ((now - 1_420_070_400_000) << 22) | 1;
        let second = first + 1;
        let copy = state.clone();
        let opened = |s: &State, id| matches!(open_row(s, ALICE, channel, ALICE, id, &wire), Some(Row::Opened(_)));
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| opened(&state, first));
            let b = scope.spawn(|| opened(&copy, second));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(a, b);
        assert_eq!(opened(&state, first), a);
        assert_eq!(opened(&state, second), b);
        assert_eq!(editable_text(&state, ALICE, CHANNEL, first, &wire).is_some(), a);
        assert_eq!(editable_text(&state, ALICE, CHANNEL, second, &wire).is_some(), b);
    }

    #[test]
    fn identical_page_cache_is_scoped_by_roster_channel_and_time() {
        let mut requests = HistoryRequests::default();
        let peers = vec![BOB.to_owned()];
        requests.verified = Some((1, [3; 32], peers.clone(), Instant::now()));
        assert!(requests.unchanged(1, &[3; 32], &peers));
        assert!(!requests.unchanged(1, &[4; 32], &peers));
        assert!(!requests.unchanged(2, &[3; 32], &peers));
        assert!(!requests.unchanged(1, &[3; 32], &[]));
        requests.verified.as_mut().unwrap().3 -= Duration::from_secs(61);
        assert!(!requests.unchanged(1, &[3; 32], &peers));
    }

    #[test]
    fn a_long_detached_text_is_cut_at_a_character() {
        assert_eq!(shown_text("short"), ("short".to_owned(), true));
        let fits = "x".repeat(MAX_SHOWN_TEXT);
        assert_eq!(shown_text(&fits), (fits.clone(), true));
        let long = format!("a{}", "é".repeat(MAX_SHOWN_TEXT));
        let (shown, all) = shown_text(&long);
        assert!(!all);
        assert_eq!(shown, format!("a{}…", "é".repeat(MAX_SHOWN_TEXT / 2 - 1)));
    }

    #[test]
    fn published_keys_are_readable_while_the_account_lock_is_held() {
        let keys = Keys::default();
        let account = Mutex::new(());
        let state = Arc::new(State::new(identity()));
        keys.set(7, state.clone());
        let _held = account.lock().unwrap();
        // Phoenix's UI thread reads these without the account lock.
        assert!(Arc::ptr_eq(&keys.get(7).unwrap(), &state));
        assert!(keys.get(8).is_none());
        // Opening another signed-in account keeps the first one's keys.
        let other = Arc::new(State::new(identity()));
        keys.set(8, other.clone());
        assert!(Arc::ptr_eq(&keys.get(7).unwrap(), &state));
        assert!(Arc::ptr_eq(&keys.get(8).unwrap(), &other));
        assert_eq!(keys.users(), [7, 8]);
        keys.clear();
        assert!(keys.get(7).is_none() && keys.get(8).is_none());
    }

    #[test]
    fn another_accounts_list_of_members_is_refused() {
        let (alice, bob): (u64, u64) = (ALICE.parse().unwrap(), BOB.parse().unwrap());
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        // Alice and Bob, both signed in here, are in a group with Mallory.
        let to_alice = roster(alice, true, ids(&[MALLORY, BOB])).unwrap();
        assert!(to_alice.participant_user_ids.contains(&BOB.to_owned()), "her other account is a member too");
        assert!(roster(bob, true, ids(&[MALLORY, ALICE])).unwrap().participant_user_ids.contains(&ALICE.to_owned()));
        // The list Discord gives Alice leaves her out: sealed with it, Bob's
        // message would be one she cannot read.
        assert!(roster(bob, true, ids(&[MALLORY, BOB])).is_err());
        assert!(roster(alice, false, ids(&[BOB])).is_ok());
        assert!(roster(alice, false, ids(&[ALICE])).is_err());
    }

    #[test]
    fn a_row_no_account_can_open_says_whose_view_it_is() {
        let row: serde_json::Value =
            serde_json::from_str(&viewed_by(closed_row(state::Closed::NotForYou), 7)).unwrap();
        assert_eq!((row["account"].as_str(), row["row_only"].as_bool()), (Some("7"), Some(true)));
        assert!(row["text"].as_str().unwrap().contains("not for you"));
        let opened: serde_json::Value = serde_json::from_str(&row_json("hi", Some("hi"), None, 0)).unwrap();
        assert!(opened.get("account").is_none(), "what a message says reads the same to every account");
    }

    #[test]
    fn a_row_opens_with_whichever_signed_in_account_it_was_sealed_for() {
        const CAROL: &str = "1100000000000000004";
        let now = pcem::now();
        let channel: u64 = CHANNEL.parse().unwrap();
        let message = ((now - 1_420_070_400_000) << 22) | 1;
        let carol = identity();
        let carol_public = carol.public(CAROL).unwrap();
        let talks_with_carol = |local: pcem::Identity| {
            let mut state = State::new(local);
            let snapshot = Snapshot { kind: Kind::Dm, participant_user_ids: vec![CAROL.into()] };
            state.configure(CHANNEL, snapshot.clone(), &snapshot.participant_user_ids).unwrap();
            state.observe_announcement(carol_public.clone(), now, now, now);
            state.verify(CAROL, &carol_public.fingerprint).unwrap();
            state
        };
        let (alice, bob): (u64, u64) = (ALICE.parse().unwrap(), BOB.parse().unwrap());
        let bob_state = talks_with_carol(identity());
        let bob_public = bob_state.identity.public(BOB).unwrap();
        let keys = Keys::default();
        keys.set(alice, Arc::new(talks_with_carol(identity())));
        keys.set(bob, Arc::new(bob_state));
        let to_bob = pcem::encrypt(&carol, CAROL, CHANNEL, &[bob_public], "hi bob", &[], now, 1).unwrap();

        // Phoenix shows Alice, or the host has yet to see it switch: Bob's
        // keys still open the row sealed for him.
        let opened = open_as_any(&keys, Some(alice), channel, CAROL, message, &to_bob);
        assert!(matches!(opened, Some((user, Row::Opened(plain))) if user == bob && plain.contains("hi bob")));
        let opened = open_as_any(&keys, None, channel, CAROL, message, &to_bob);
        assert!(matches!(opened, Some((user, Row::Opened(_))) if user == bob));
        // A copy pasted by someone else is still a copy to every account.
        let pasted = open_as_any(&keys, Some(alice), channel, MALLORY, message, &to_bob);
        assert!(matches!(pasted, Some((user, Row::Misplaced)) if user == bob));
        // No account's keys, nothing opened.
        assert!(open_as_any(&Keys::default(), Some(alice), channel, CAROL, message, &to_bob).is_none());
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;

    #[test]
    fn a_conversations_page_is_asked_for_once_at_a_time() {
        let mut requests = HistoryRequests::default();
        let first = requests.start(17).unwrap();
        let other_chat = requests.start(18).unwrap();
        assert!(requests.start(17).is_none());
        assert!(requests.finish(18, &other_chat));
        assert!(requests.finish(17, &first));
        let next = requests.start(17).unwrap();
        assert!(!requests.finish(17, &first), "a late reply counts for no other request");
        assert!(requests.finish(17, &next));
    }

    #[test]
    fn a_verify_click_trusts_only_the_key_its_button_showed() {
        const BOB: &str = "1100000000000000002";
        let now = pcem::now();
        let identity = || pcem::Identity::generate(pcem::now()).unwrap();
        let mut state = State::new(identity());
        let first = identity().public(BOB).unwrap();
        state.observe_announcement(first.clone(), now, now, now);
        let id = verify_id(BOB, &first.fingerprint);
        // The longest user ID still fits the host's 64-byte item IDs.
        assert!(verify_id("18446744073709551615", &first.fingerprint).len() <= 64);
        let (peer, shown) = verify_target(&id).unwrap();
        assert_eq!(peer, BOB);
        assert!(verify_target("verify:").is_none());
        assert!(verify_target(&format!("verify:{BOB}")).is_none());
        assert!(verify_target(&format!("verify:{BOB}:")).is_none());

        // A second announcement lands after the menu was drawn.
        let second = identity().public(BOB).unwrap();
        state.observe_announcement(second.clone(), now, now + 100, now);
        assert_eq!(state.candidate(BOB).unwrap().identity.fingerprint, second.fingerprint);
        assert!(verify_shown(&mut state, peer, shown).is_err());
        assert!(!state.trusted_peers.contains_key(BOB));

        let id = verify_id(BOB, &second.fingerprint);
        let (peer, shown) = verify_target(&id).unwrap();
        verify_shown(&mut state, peer, shown).unwrap();
        assert_eq!(state.trusted_peers[BOB].identity.fingerprint, second.fingerprint);
        verify_shown(&mut state, peer, shown).expect("a second click asks for what is so already");
        assert!(verify_shown(&mut state, BOB, &first.fingerprint[..VERIFY_TAG]).is_err());
    }

    #[test]
    fn encrypted_photo_keeps_its_type_and_dimensions_even_with_an_old_mp4_label() {
        // `meta` > `iprp` > `ipco` > one 640x480 `ispe`.
        let ipco = b"\0\0\0\x1cipco\0\0\0\x14ispe\0\0\0\0\0\0\x02\x80\0\0\x01\xe0";
        let meta = [b"\0\0\0\x30meta\0\0\0\0\0\0\0\x24iprp".as_slice(), ipco].concat();
        let mut photo = [b"\0\0\0\x14ftypheix\0\0\0\0mif1".as_slice(), &meta].concat();
        for (brand, expected) in [(b"heix", "image/heic"), (b"heic", "image/heic"), (b"avif", "image/avif")] {
            photo[8..12].copy_from_slice(brand);
            let mime = effective_mime("video/mp4", "photo.bin", &photo);
            assert_eq!(mime, expected);
            let file = pcem::attachment::File { name: "photo.bin", mime: &mime, data: &photo, spoiler: true };
            let (body, blobs) = pcem::attachment::seal("100000000000000001", "100000000000000002", "", &[file]).unwrap();
            let bundle = pcem::attachment::parse(&body).unwrap().bundle.unwrap();
            let opened = bundle.open("100000000000000001", "100000000000000002", &blobs).unwrap();
            assert_eq!(opened[0].mime, expected);
            assert_eq!(opened[0].width.zip(opened[0].height), Some((640, 480)));
            assert!(opened[0].spoiler);
            assert_eq!(opened[0].data.as_slice(), &photo[..]);
        }
    }

    #[test]
    fn effective_mime_normalizes_and_sniffs_media() {
        assert_eq!(effective_mime("", "a", b"\0\0\0\x14ftypmif1\0\0\0\0avif"), "image/avif");
        assert_eq!(effective_mime("", "a", b"\0\0\0\x10ftypmif1\0\0\0\0heic"), "image/heif");
        assert_eq!(effective_mime("", "a", b"\0\0\0\x14ftypM4A \0\0\0\0isom"), "audio/mp4");
        assert_eq!(effective_mime("IMAGE/PNG; charset=utf-8", "x", b""), "image/png");
        assert_eq!(
            effective_mime("application/octet-stream", "clip.bin", b"\x89PNG\r\n\x1a\nxxxx"),
            "image/png"
        );
        assert_eq!(
            effective_mime("", "img", b"\x00\x00\x00\x18ftypavif\x00\x00"),
            "image/avif"
        );
        assert_eq!(
            effective_mime("", "vid", b"\x00\x00\x00\x18ftypisom\x00\x00"),
            "video/mp4"
        );
        assert_eq!(
            effective_mime("", "vid", b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81"),
            "video/webm"
        );
        assert_eq!(effective_mime("", "photo.webp", b"not-riff"), "image/webp");
    }

    #[test]
    fn parses_webm_pixel_dimensions_from_ebml_tracks() {
        // Minimal EBML + Segment(unknown size) + Tracks + TrackEntry + Video(PixelWidth=1920, PixelHeight=1080)
        let mut webm = Vec::new();
        webm.extend_from_slice(b"\x1a\x45\xdf\xa3\x80"); // EBML header (size 0)
        webm.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]); // Segment unknown size
        // Video element: 0xE0, size 8: [0xB0, 0x82, 0x07, 0x80, 0xBA, 0x82, 0x04, 0x38]
        let video = [0xE0, 0x88, 0xB0, 0x82, 0x07, 0x80, 0xBA, 0x82, 0x04, 0x38];
        // TrackEntry: 0xAE, size 10
        let mut track_entry = vec![0xAE, 0x80 | (video.len() as u8)];
        track_entry.extend_from_slice(&video);
        // Tracks: 0x1654AE6B, size 12
        webm.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B, 0x80 | (track_entry.len() as u8)]);
        webm.extend_from_slice(&track_entry);
        assert_eq!(video_dimensions(&webm), Some((1920, 1080)));
    }

    #[test]
    fn attachment_meta_cache_stores_and_evicts() {
        let mut cache = AttachmentMetaCache::default();
        let msg: DiscordMessage = serde_json::from_str(
            r#"{
                "id": "999999999999999999",
                "channel_id": "42",
                "author": { "id": "111111111111111111" },
                "content": "",
                "attachments": [{
                    "id": "123456789012345678",
                    "filename": "pc-test-0.pcaf",
                    "size": 128,
                    "url": "https://cdn.discordapp.com/attachments/1/2/pc-test-0.pcaf"
                }]
            }"#,
        )
        .unwrap();
        assert!(cache.needs_latest(42));
        cache.insert_messages(42, std::slice::from_ref(&msg), true);
        assert!(!cache.needs_latest(42));
        let hit = cache.get(42, 999999999999999999).unwrap();
        assert_eq!(hit.len(), 1);
        cache.insert_messages(43, std::slice::from_ref(&msg), true);
        cache.forget(42, 999999999999999999);
        cache.forget(42, 999999999999999999);
        assert!(cache.get(42, 999999999999999999).is_none());
        assert!(cache.get(43, 999999999999999999).is_some());
        assert_eq!(cache.order.len(), 1);
        assert!(!cache.needs_latest(42));
        let before = cache.epoch;
        cache.in_flight.insert(42, Default::default());
        cache.clear();
        assert_ne!(cache.epoch, before);
        assert!(cache.in_flight.is_empty());
        assert!(cache.get(42, 999999999999999999).is_none());
        assert!(cache.needs_latest(42));
    }

    #[test]
    fn sent_cache_checks_the_whole_bundle_before_copying() {
        assert!(RecentSentBundles::fits([1, RECENT_SENT_MAX_BYTES - 1].into_iter()));
        assert!(!RecentSentBundles::fits([1, RECENT_SENT_MAX_BYTES].into_iter()));
        assert!(!RecentSentBundles::fits([usize::MAX].into_iter()));
    }

    #[test]
    fn recent_sent_bundles_caches_and_clears() {
        let mut cache = RecentSentBundles::default();
        let id = [7u8; 16];
        let root = [9u8; 32];
        cache.insert(
            42,
            id,
            root,
            vec![SentFile {
                name: "pic.png".into(),
                mime: "image/png".into(),
                data: zeroize::Zeroizing::new(vec![1, 2, 3, 4]),
                spoiler: false,
                width: Some(64),
                height: Some(32),
            }],
        );
        let hit = cache.get(42, id, root).unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].name, "pic.png");
        assert_eq!(hit[0].width, Some(64));
        assert_eq!(hit[0].height, Some(32));
        assert!(cache.get(43, id, root).is_none());
        cache.clear();
        assert!(cache.get(42, id, root).is_none());
    }
}

struct SecureMessaging {
    shared: Arc<Shared>,
    poller: Option<TaskHandle>,
}

impl Plugin for SecureMessaging {
    fn new(host: Host) -> std::result::Result<Self, Status> {
        Ok(Self {
            shared: Arc::new(Shared {
                host,
                messaging: host.messaging()?,
                desktop: host.desktop()?,
                devices: host.devices()?,
                data: host.data_dir()?,
                account: Mutex::new(None),
                keys: Arc::default(),
                notices: Default::default(),
                locks: Default::default(),
                open_menu: Default::default(),
                lacking: Default::default(),
                polls: AtomicU32::new(0),
                settings_readiness: Mutex::new(None),
                hardware_pending: AtomicBool::new(false),
                projector_status: AtomicI32::new(protoncord_phoenix_api::UNSUPPORTED),
                preview_status: AtomicI32::new(protoncord_phoenix_api::UNSUPPORTED),
                channels: Mutex::new(BTreeMap::new()),
                attachment_cache: Mutex::new(AttachmentMetaCache::default()),
                recent_sent: Mutex::new(RecentSentBundles::default()),
                seals_files: AtomicBool::new(false),
                reseals_edits: AtomicBool::new(false),
                long_texts: Mutex::default(),
                prepared: Default::default(),
                editing: Default::default(),
                files: Mutex::new(files::FileJobs::default()),
                files_ready: Condvar::new(),
                announced: Mutex::new(keycard::Announcements::default()),
                closed: Default::default(),
                this: Mutex::new(std::sync::Weak::new()),
            }),
            poller: None,
        })
    }

    fn start(&mut self) -> std::result::Result<(), Status> {
        let shared = Arc::downgrade(&self.shared);
        self.shared
            .messaging
            .set_encryptor(move |user, channel, text| {
                shared.upgrade()?.encrypt(user, channel, text)
            })?;
        // Markdown has no authenticated author or message ID. Keep its
        // labels generic even if the account opted into Windows previews.
        if self.shared.messaging.set_decryptor(|_, text| inline_label(text)).is_err() {
            self.shared.host.log(LogLevel::WARN, "Phoenix cannot label encrypted previews");
        }
        let projecting = Arc::downgrade(&self.shared);
        let registered = self
            .shared
            .messaging
            .set_projector(move |channel, message, author, envelope| {
                projecting
                    .upgrade()?
                    .project_message(channel, message, author, envelope)
            });
        let status = registered.err().unwrap_or(protoncord_phoenix_api::OK);
        self.shared.projector_status.store(status, Ordering::Release);
        if status != protoncord_phoenix_api::OK {
            self.shared.host.log(
                LogLevel::WARN,
                &format!("Secure Messaging cannot display encrypted messages in chat (projector status {status})"),
            );
        }
        self.shared.register_previews();
        let sealing = Arc::downgrade(&self.shared);
        let seals_files = self
            .shared
            .messaging
            .set_file_sealer(move |user, channel, text, files| {
                let shared = sealing.upgrade()?;
                let result = shared.check_destination(user, channel).and_then(|target| shared.seal_files(&target, text, files));
                shared.sent(user, channel, result)
            })
            .is_ok();
        self.shared.seals_files.store(seals_files, Ordering::Release);
        if !seals_files {
            self.shared.host.log(
                LogLevel::WARN,
                "This ProtonnCord cannot send attachments in protected conversations",
            );
        }
        // A host without it seals files when their message is sent.
        let (preparing, finishing) = (Arc::downgrade(&self.shared), Arc::downgrade(&self.shared));
        let _ = self.shared.messaging.set_file_preparer(
            move |user, channel, files| preparing.upgrade()?.prepare_files(user, channel, files),
            move |user, channel, number, text| finishing.upgrade()?.finish_files(user, channel, number, text),
        );
        let forwarding = Arc::downgrade(&self.shared);
        if self
            .shared
            .messaging
            .set_forwarder(move |user, destination, source| {
                let shared = forwarding.upgrade()?;
                let result = shared.seal_forward(user, destination, source);
                shared.sent(user, destination, result)
            })
            .is_err()
        {
            self.shared.host.log(
                LogLevel::WARN,
                "This ProtonnCord cannot forward messages into protected conversations",
            );
        }
        let (opening, editing, resealing) =
            (Arc::downgrade(&self.shared), Arc::downgrade(&self.shared), Arc::downgrade(&self.shared));
        if self
            .shared
            .messaging
            .set_editor(
                move |user, channel, message, envelope| {
                    opening.upgrade()?.editable(user, channel, message, envelope)
                },
                move |user, channel, message, text| {
                    editing.upgrade()?.edit(user, channel, message, text)
                },
            )
            .is_err()
        {
            self.shared.host.log(
                LogLevel::WARN,
                "This ProtonnCord cannot edit messages in protected conversations",
            );
        }
        let reseals_edits = self.shared.messaging.set_edit_sealer(move |user, channel, message, text| {
            let shared = resealing.upgrade()?;
            shared.sent(user, channel, shared.reseal_edit(user, channel, message, text))
        });
        self.shared.reseals_edits.store(reseals_edits.is_ok(), Ordering::Release);
        *self
            .shared
            .this
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&self.shared);
        // SAFETY: `shared` lives as long as this plugin instance, and the
        // host delivers events only while its generation is active.
        unsafe {
            self.shared
                .host
                .settings()?
                .set_handler(Some(on_event), Arc::as_ptr(&self.shared).cast_mut().cast())?;
        }
        // Register the UI immediately. Opening the vault and constructing its
        // account-specific controls belongs to the existing background poll.
        self.shared.publish_readiness(Err(OPENING));
        let shared = self.shared.clone();
        self.poller = Some(self.shared.host.tasks()?.every(
            Duration::from_millis(100),
            POLL,
            move || {
                shared.poll();
                TimerAction::Continue
            },
        )?);
        self.shared
            .host
            .log(LogLevel::INFO, "Secure Messaging started");
        Ok(())
    }

    fn stop(&mut self) -> std::result::Result<(), Status> {
        self.poller = None;
        self.shared
            .attachment_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.shared
            .recent_sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.shared.prepared.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.shared.long_texts.lock().unwrap_or_else(PoisonError::into_inner).clear();
        *self.shared.editing.lock().unwrap_or_else(PoisonError::into_inner) = None;
        // The host forgets every row of a plugin that stops.
        let _ = self.shared.files.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.shared
            .announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.shared.closed.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.shared.notices.lock().unwrap_or_else(PoisonError::into_inner).clear();
        *self.shared.open_menu.lock().unwrap_or_else(PoisonError::into_inner) = menu::Open::default();
        *self.shared.lock() = None;
        self.shared.keys.clear();
        Ok(())
    }
}

export_plugin! {
    type: SecureMessaging,
    id: "protonncord.secure-messaging",
    name: "Secure Messaging",
    version: "0.4.14",
    capabilities: ["messaging", "settings", "tasks", "desktop", "devices"]
}
