//! PCEM secure messaging service. The lock in a DM's message bar turns a
//! conversation's encryption on and off and shows who it is encrypted to.
//! The settings page manages identity and vault import.

mod chat;
mod files;
mod forward;
mod keycard;
mod onekey;
mod previews;
mod reader;
mod state;
mod vault;
mod webauthn;

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_DANGER, COMPOSER_DMS_ONLY, COMPOSER_EVENT_ID, COMPOSER_NEUTRAL, COMPOSER_WARNING,
    Desktop, Devices, FileToSeal, Host, LogLevel, Messaging, PcStr, Plugin, SealedFiles, Settings, SettingsItem,
    Status, TaskHandle, TimerAction, export_plugin,
};
use protonncord_pcem as pcem;
use serde::Deserialize;
use state::{ChannelStatus, Incoming, Kind, Review, Snapshot, State};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ffi::c_void,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};
use vault::{LegacyVaultStatus, Vault};

const POLL: Duration = Duration::from_secs(6);
const MEMBERS_PER_PAGE: usize = 4;
/// What a send or Resume says when it finds a group's members changed.
const MEMBERS_CHANGED: &str = "The group membership changed. Review the participants before sending";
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

struct Account {
    user: u64,
    vault: Vault,
    state: State,
    keys: Arc<Keys>,
    write_failed: bool,
    revision: u64,
    history: Option<(u64, Vec<DiscordMessage>)>,
    pending_history: HistoryRequests,
    legacy_status: LegacyVaultStatus,
}

#[derive(Default)]
struct HistoryRequests {
    pending: BTreeMap<u64, Arc<()>>,
    last_polled: String,
}

impl HistoryRequests {
    /// Resume after the previous batch, even if its last chat has since
    /// disappeared or been verified. Visit each key at most once per poll.
    fn poll_channels<T>(
        &mut self,
        chats: &BTreeMap<String, T>,
        focus: Option<u64>,
        needs_review: impl Fn(&str) -> bool,
    ) -> BTreeSet<String> {
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let focus = focus.map(|id| id.to_string());
        let cursor = self.last_polled.as_str();
        let ordered = chats
            .range::<str, _>((Excluded(cursor), Unbounded))
            .chain(chats.range::<str, _>((Unbounded, Included(cursor))));
        let mut batch = BTreeSet::new();
        for (id, _) in ordered {
            if Some(id) != focus.as_ref() && needs_review(id) {
                self.last_polled.clone_from(id);
                batch.insert(id.clone());
                if batch.len() == 3 {
                    break;
                }
            }
        }
        batch.extend(focus);
        batch
    }

    fn start(&mut self, channel: u64, background: bool) -> Option<Arc<()>> {
        if background && self.pending.contains_key(&channel) {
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
    fn seal_composer_text(
        &mut self,
        channel: &str,
        text: &str,
        group_membership: impl FnOnce() -> Result<Snapshot>,
    ) -> Result<String> {
        self.check_membership(channel, group_membership)?;
        self.seal_text(channel, text)
    }

    /// Before a group send, the live membership must still be the pinned one.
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
            next.review_membership(channel, snapshot);
            self.save(next)?;
            return Err(MEMBERS_CHANGED);
        }
        Ok(())
    }

    fn save(&mut self, mut next: State) -> Result<()> {
        let result = self.vault.save(&next);
        // Failed writes still publish the state so sends stay blocked. Never
        // enable plaintext notifications on a failed write, but honor Off.
        if result.is_err() {
            next.notification_previews &= self.state.notification_previews;
        }
        self.revision = self.revision.wrapping_add(1);
        self.history = None;
        self.write_failed = result.is_err();
        self.state = next;
        self.keys.set(self.user, Arc::new(self.state.clone()));
        result
    }

    fn seal_text(&mut self, id: &str, text: &str) -> Result<String> {
        let mentioned = self
            .state
            .selected(id)
            .map(|recipients| mentions(text, &self.user.to_string(), &recipients))
            .unwrap_or_default();
        self.seal_body(id, &pcem::attachment::escape_text(text), &mentioned)
    }

    fn blocked_reason(&self, id: &str) -> &'static str {
        if self.write_failed {
            "Sending blocked. Secure Messaging could not save your settings"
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
            .ok_or("Secure Messaging recipients need verification")?;
        // A reader keeps the newest counter of a message and refuses to go
        // back, so an edit needs a higher one. Check the exact counter we
        // will seal before spending it: the editor's earlier preview may be
        // stale, especially for a clock-based counter.
        let counter = self.state.next_counter()?;
        if counter <= previous {
            return Err("This message was sent with a newer counter, so it cannot be edited here");
        }
        let envelope = pcem::encrypt(&self.state.identity, &local, id, &recipients, body, mentioned, pcem::now(), counter)
            .map_err(|error| if error == pcem::Error::TooLong {
                "Encrypted message exceeds Discord's 2,000-character limit. Shorten the text or select fewer recipients"
            } else {
                "Secure Messaging could not encrypt this message"
            })?;
        let mut next = self.state.clone();
        next.send_counter = counter;
        self.save(next)?;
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
        const UNREADABLE: &str = "This message could not be authenticated, so it cannot be edited";
        let local = self.user.to_string();
        if original.author.id != local {
            return Err("Only your own encrypted messages can be edited");
        }
        let mut input = original.incoming(channel).ok_or(UNREADABLE)?;
        let envelope = pcem::Envelope::parse(&original.content, channel, &local).map_err(|_| UNREADABLE)?;
        if !self.state.check_row(&mut input, &envelope) {
            return Err(UNREADABLE);
        }
        let plain = zeroize::Zeroizing::new(
            self.state.open_message(&local, &input, &envelope).map_err(|_| UNREADABLE)?,
        );
        if envelope.counter() >= MOBILE_COUNTERS {
            return Err("Messages sent from ProtonnCord Mobile cannot be edited on desktop");
        }
        let content = pcem::attachment::parse(&plain).map_err(|_| UNREADABLE)?;
        if content.detached.is_some() {
            return Err("Long encrypted messages cannot be edited");
        }
        if content.bundle.as_ref().map_or(0, |bundle| bundle.count()) != original.attachments.len() {
            return Err("The encrypted attachments of this message changed, so it cannot be edited");
        }
        if text.is_empty() && content.bundle.is_none() && content.stickers.is_empty() {
            return Err("An encrypted message cannot be edited to be empty");
        }
        let body = pcem::attachment::retext(&plain, text).map_err(|error| {
            if error == pcem::Error::TooLong {
                "Edited message exceeds Discord's 2,000-character limit"
            } else {
                UNREADABLE
            }
        })?;
        self.check_membership(channel, group_membership)?;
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
    feedback: Mutex<String>,
    /// Last account readiness reported by the background poller.
    settings_readiness: Mutex<Option<Result<u64>>>,
    hardware_pending: AtomicBool,
    /// Whether the host can show verified messages and attachments in chat.
    projector_status: AtomicI32,
    /// How registering the notification preview went: OK, or why not.
    preview_status: AtomicI32,
    /// The conversation whose lock menu was opened last.
    focus: Mutex<Option<u64>>,
    /// Current pagination page per channel for large group DMs.
    member_page: Mutex<BTreeMap<u64, usize>>,
    /// Cached Discord channel names and participant display names.
    channels: Mutex<BTreeMap<u64, ChannelMeta>>,
    /// Per-channel cache of Discord message attachment metadata + in-flight fetch coalescing.
    attachment_cache: Mutex<AttachmentMetaCache>,
    /// Bounded zeroizing RAM cache of recently sent bundles for instant self-projection.
    recent_sent: Mutex<RecentSentBundles>,
    /// Rows' files being opened, and what the finished ones came to.
    files: Mutex<files::FileJobs>,
    /// Told when a file task is queued.
    files_ready: Condvar,
    /// Key announcements whose rows offer Verify key.
    announced: Mutex<keycard::Announcements>,
    /// This `Shared`, for events that queue work needing an `Arc`.
    this: Mutex<std::sync::Weak<Shared>>,
}

/// Keep display failures separate from the vault and per-conversation
/// sending status. They persist across account changes and settings refreshes.
fn add_display_warning(status: Status, items: &mut Vec<SettingsItem<'_>>) {
    let subtitle = match status {
        protoncord_phoenix_api::OK => return,
        protoncord_phoenix_api::DENIED => "Check Read messages and Message display in Secure Messaging permissions.",
        protoncord_phoenix_api::UNSUPPORTED => {
            "Check for updates in ProtonnCord → Diagnostics, then restart Discord. Keep your existing keys."
        }
        protoncord_phoenix_api::CONFLICT => {
            "Another plugin is displaying encrypted messages. Turn it off in ProtonnCord → Plugins, then restart Discord."
        }
        _ => "Restart Discord. If this continues, open the logs in ProtonnCord → Diagnostics.",
    };
    items.insert(0, SettingsItem::Text {
        title: "Encrypted messages and files can’t be displayed in chat",
        subtitle,
    });
}

// Owned row buffers so `SettingsItem` can borrow them cleanly.
enum OwnedItem {
    Text {
        title: String,
        subtitle: String,
    },
    Section {
        title: String,
    },
    Button {
        id: String,
        title: String,
        subtitle: String,
        label: String,
    },
    Switch {
        id: String,
        title: String,
        subtitle: String,
        checked: bool,
    },
}

/// Shows the lock in `channel` (0: every DM and group DM without a state of
/// its own), never in a server's channels, where there is nothing to
/// encrypt. A host from before `COMPOSER_DMS_ONLY` takes the state alone.
fn set_lock(settings: Settings, channel: u64, state: u32, tooltip: &str) {
    if settings.set_composer(channel, state | COMPOSER_DMS_ONLY, tooltip) == Err(protoncord_phoenix_api::UNSUPPORTED) {
        let _ = settings.set_composer(channel, state, tooltip);
    }
}

/// What the lock shows for each conversation status.
fn composer_state(status: ChannelStatus) -> (u32, &'static str) {
    match status {
        ChannelStatus::Off => (
            COMPOSER_NEUTRAL,
            "Secure Messaging is off · Click to open menu",
        ),
        ChannelStatus::On => (COMPOSER_ACTIVE, "Secure Messaging is on · Click to manage"),
        ChannelStatus::NeedsReview => (
            COMPOSER_WARNING,
            "Sending blocked · Review this conversation in the lock menu",
        ),
        ChannelStatus::Unverified => (
            COMPOSER_WARNING,
            "Sending blocked · Open the lock to check recipient keys",
        ),
        ChannelStatus::Paused => (
            COMPOSER_WARNING,
            "Secure Messaging is paused · Click to resume",
        ),
        ChannelStatus::Locked => (
            COMPOSER_DANGER,
            "Secure Messaging is locked · Click for details",
        ),
        ChannelStatus::Failed => (
            COMPOSER_DANGER,
            "Secure Messaging error · Click for details",
        ),
    }
}

/// What the switch row says beneath "Encrypt"; nothing when all is well.
fn status_text(status: ChannelStatus) -> &'static str {
    match status {
        ChannelStatus::Off | ChannelStatus::On => "",
        ChannelStatus::NeedsReview => "Review recipients to send",
        ChannelStatus::Unverified => "Verify recipients to send",
        ChannelStatus::Paused => "Paused",
        ChannelStatus::Locked => "Waiting for Discord sign-in",
        ChannelStatus::Failed => "Vault unavailable",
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
        if channel != 0 && let Some(message) = files::retry_target(id) {
            // Reopen the row as it is now. The regular projector checks the
            // envelope again and coalesces requests for the same bundle.
            self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner).forget(channel, message);
            let _ = self.messaging.reproject(channel, message);
            return;
        }
        if id == COMPOSER_EVENT_ID && channel != 0 {
            // What an earlier visit left is not said again on opening.
            self.feedback
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            // Give the open menu content while participant details load.
            if let Ok(settings) = self.host.settings() {
                let _ = settings.set_composer_menu(channel, "Secure Messaging", "", &[
                    SettingsItem::Text { title: "Loading conversation…", subtitle: "" }
                ]);
            }
            if let Ok(user) = self.user() {
                // Open before assigning focus. Account changes clear the previous focus.
                let _ = self.open(&mut self.lock(), user);
                *self.focus.lock().unwrap_or_else(PoisonError::into_inner) = Some(channel);
                if let Err(reason) = self.refresh_channel_meta(user, channel) {
                    self.channels.lock().unwrap_or_else(PoisonError::into_inner).remove(&channel);
                    *self.feedback.lock().unwrap_or_else(PoisonError::into_inner) = reason.into();
                }
            }
            self.publish_composer_menu(channel);
            self.publish();
            return;
        }
        if channel != 0 && id == "page:next" {
            // Past the last page is the first: the menu puts it in range.
            let mut pages = self
                .member_page
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let page = pages.entry(channel).or_insert(0);
            *page = page.saturating_add(1);
            drop(pages);
            self.publish_composer_menu(channel);
            return;
        }
        let result = match id {
            _ if channel == 0 && id.starts_with("link_previews:") => self.set_link_previews(id, value != 0).map(|()| String::new()),
            _ if channel == 0 && id.starts_with("previews:") => self.set_previews(id, value != 0),
            "pause" if channel != 0 => self.pause_chat(channel),
            "setup" if channel != 0 => self.set_enabled(channel, true).map(|()| String::new()),
            _ if channel != 0 && id.starts_with("resume:") => self.resume_chat(channel, id),
            "encrypt" if channel != 0 => self.set_enabled(channel, value != 0).map(|()| String::new()),
            "announce" if channel != 0 => self
                .post_announcement(channel)
                .map(|()| "Public key shared in this conversation.".to_owned()),
            // Arc-free entry points: the hardware queue needs an Arc.
            "onekey" | "import" => match self
                .this
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .upgrade()
            {
                Some(shared) if id == "onekey" => shared
                    .onekey_setup()
                    .map(|()| "Confirm on your OneKey…".to_owned()),
                Some(shared) => shared
                    .import_old_vault()
                    .map(|()| "Migrating saved keys from old Discord…".to_owned()),
                None => Err("Secure Messaging is stopping"),
            },
            _ if channel != 0 && id.starts_with("verify:") => {
                let Some((peer_id, shown)) = verify_target(id) else {
                    return;
                };
                let result = self.verify_peer(channel, peer_id, shown);
                // A key card's row says why its key was not trusted.
                let row = self
                    .announced
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .note(channel, peer_id, shown, result.err());
                if let Some(message) = row {
                    let _ = self.messaging.reproject(channel, message);
                }
                result.map(|()| String::new())
            }
            _ if channel != 0 && id.starts_with("recipient:") => {
                let peer_id = &id["recipient:".len()..];
                self.toggle_recipient(channel, peer_id, value != 0).map(|()| String::new())
            }
            _ if channel != 0 && id.starts_with("leave:") => {
                self.toggle_recipient(channel, &id["leave:".len()..], false).map(|()| String::new())
            }
            _ => return,
        };
        self.report(result);
        if channel != 0 {
            self.publish_composer_menu(channel);
        }
    }

    /// The lock's state in each known conversation, and the default for the
    /// rest.
    fn publish_composer(&self) {
        let Ok(settings) = self.host.settings() else {
            return;
        };
        set_lock(settings, 0, COMPOSER_NEUTRAL, "Secure Messaging is off · Click to open menu");
        let channels: Vec<u64> = {
            let slot = self.lock();
            slot.as_ref()
                .map(|account| {
                    account
                        .state
                        .conversations
                        .keys()
                        .filter_map(|id| id.parse().ok())
                        .collect()
                })
                .unwrap_or_default()
        };
        for channel in channels {
            let (state, tooltip) = composer_state(self.status(channel));
            set_lock(settings, channel, state, tooltip);
        }
    }

    fn user(&self) -> Result<u64> {
        self.messaging
            .account()
            .map_err(|status| {
                if status == protoncord_phoenix_api::UNSUPPORTED {
                    "This host has no authorized Discord history or group membership connection"
                } else {
                    "Waiting for Discord sign-in"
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
            self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.files.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.announced.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.channels.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.member_page.lock().unwrap_or_else(PoisonError::into_inner).clear();
            *self.focus.lock().unwrap_or_else(PoisonError::into_inner) = None;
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
                                    .map_err(|_| "Cannot create PCEM identity")?,
                            );
                            vault.save(&state)?;
                            state
                        }
                    }
                }
            };
            self.protect(user, &state)?;
            self.keys.set(user, Arc::new(state.clone()));
            *slot = Some(Account {
                user,
                vault,
                state,
                keys: self.keys.clone(),
                write_failed: false,
                revision: 0,
                history: None,
                pending_history: HistoryRequests::default(),
                legacy_status,
            });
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
                .map_err(|_| "Cannot install the host send gate")?;
        }
        Ok(())
    }

    fn snapshot(&self, user: u64, channel: u64) -> Result<Snapshot> {
        let (group, members) = self
            .messaging
            .recipients(channel)
            .map_err(|_| "Cannot confirm the members of this DM")?;
        let local = user.to_string();
        let mut members: Vec<_> = members
            .into_iter()
            .filter(|&id| id != user)
            .map(|id| id.to_string())
            .collect();
        members.sort_unstable();
        let snapshot = Snapshot {
            kind: if group { Kind::GroupDm } else { Kind::Dm },
            participant_user_ids: members,
        };
        if !snapshot.valid(&local) {
            return Err("Invalid Discord DM membership");
        }
        Ok(snapshot)
    }

    pub(crate) fn status(&self, channel: u64) -> ChannelStatus {
        let Ok(user) = self.user() else {
            return ChannelStatus::Locked;
        };
        let mut slot = self.lock();
        match self.open(&mut slot, user) {
            Ok(account) if !account.write_failed => {
                let status = account.state.channel_status(&channel.to_string());
                if status == ChannelStatus::Off
                    && self.messaging.is_protected(user, channel).unwrap_or(true)
                {
                    ChannelStatus::NeedsReview
                } else {
                    status
                }
            }
            Ok(_) => ChannelStatus::Failed,
            Err(vault::VAULT_IN_USE | vault::VAULT_UNAVAILABLE) => ChannelStatus::Locked,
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
            account.save(next)?;
        }
        drop(slot);
        let _ = self.messaging.invalidate_projections();
        Ok(())
    }

    pub(crate) fn set_enabled(&self, channel: u64, enabled: bool) -> Result<()> {
        let user = self.user()?;
        if enabled {
            // Turning encryption on posts nothing in the conversation: the
            // key is shared only with Share in the lock menu.
            self.enable(user, channel)?;
        } else {
            self.disable(user, channel)?;
        }
        self.publish();
        Ok(())
    }

    fn enable(&self, user: u64, channel: u64) -> Result<()> {
        let snapshot = self.snapshot(user, channel)?;
        let id = channel.to_string();
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.enable_chat(&id, snapshot)?;
        self.messaging
            .set_protected(user, channel, true)
            .map_err(|_| "Cannot install the host send gate")?;
        account.save(next)?;
        Ok(())
    }

    fn disable(&self, user: u64, channel: u64) -> Result<()> {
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
            .map_err(|_| "Cannot update the host send gate")
    }

    pub(crate) fn fingerprint(&self) -> Result<String> {
        let user = self.user()?;
        let mut slot = self.lock();
        let public = self
            .open(&mut slot, user)?
            .state
            .identity
            .public(&user.to_string())
            .map_err(|_| "Cannot read the PCEM identity")?;
        pcem::display_fingerprint(&public.fingerprint).map_err(|_| "Invalid PCEM fingerprint")
    }

    /// Trusts the key whose fingerprint the clicked Verify button showed.
    fn verify_peer(&self, channel: u64, peer_id: &str, shown: &str) -> Result<()> {
        let user = self.user()?;
        let snapshot = self.snapshot(user, channel)?;
        if !snapshot.participant_user_ids.iter().any(|id| id == peer_id) {
            return Err("That user is not in this conversation");
        }
        // A key card's row: its announcement counts as just seen, however
        // long ago it was posted, since the user is looking at it.
        let row = self
            .announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .find(channel, peer_id, shown);
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        if let Some((message, text)) = row
            && let Ok((identity, announced_at)) = pcem::verify_announcement(&text, peer_id)
        {
            next.observe_announcement(identity, announced_at, keycard::posted_at(message), pcem::now());
        }
        verify_shown(&mut next, peer_id, shown)?;
        account.save(next)?;
        drop(slot);
        let _ = self.messaging.invalidate_projections();
        self.publish_composer();
        Ok(())
    }

    fn toggle_recipient(&self, channel: u64, peer_id: &str, include: bool) -> Result<()> {
        let user = self.user()?;
        let snapshot = self.snapshot(user, channel)?;
        if !snapshot.participant_user_ids.iter().any(|id| id == peer_id) {
            return Err("That user is not in this conversation");
        }
        let cid = channel.to_string();
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let members_changed = account.state.conversations.get(&cid).is_some_and(|c| c.snapshot != snapshot);
        let mut next = account.state.clone();
        next.change_recipient(&cid, snapshot, peer_id, include)?;
        account.save(next)?;
        drop(slot);
        if members_changed {
            // The menu lists the members the selection was kept against.
            let _ = self.refresh_channel_meta(user, channel);
        }
        let _ = self.messaging.invalidate_projections();
        self.publish_composer();
        Ok(())
    }

    fn post_announcement(&self, channel: u64) -> Result<()> {
        let user = self.user()?;
        let local = user.to_string();
        let announcement = {
            let mut slot = self.lock();
            let account = self.open(&mut slot, user)?;
            pcem::announce(&account.state.identity, &local)
                .map_err(|_| "Cannot create a PCEM key announcement")?
        };
        self.messaging
            .post(channel, &announcement)
            .map_err(|_| "Posting the key announcement failed")?;
        Ok(())
    }

    fn refresh_channel_meta(&self, user: u64, channel: u64) -> Result<ChannelMeta> {
        let json = self
            .messaging
            .channel_info(channel)
            .map_err(|_| "Cannot load conversation details")?;
        let info: DiscordChannel =
            serde_json::from_str(&json).map_err(|_| "Cannot parse conversation details")?;
        let group = match info.kind {
            1 => false,
            3 => true,
            _ => return Err("Not a DM or group DM"),
        };
        let local = user.to_string();
        let mut participants: Vec<Participant> = info
            .recipients
            .into_iter()
            .filter(|r| r.id != local)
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
        let snapshot = Snapshot {
            kind: if group { Kind::GroupDm } else { Kind::Dm },
            participant_user_ids: participants.iter().map(|p| p.id.clone()).collect(),
        };
        if !snapshot.valid(&local) || self.user()? != user {
            return Err("Cannot confirm the current members of this conversation");
        }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let id = channel.to_string();
        if account.state.conversations.get(&id).is_some_and(|c| c.protected() && c.snapshot != snapshot) {
            let mut next = account.state.clone();
            if next.review_membership(&id, snapshot) {
                account.save(next)?;
            }
        }
        drop(slot);
        let meta = ChannelMeta {
            name: info.name.filter(|n| !n.trim().is_empty()),
            group,
            participants,
        };
        self.channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(channel, meta.clone());
        Ok(meta)
    }

    /// Queue hardware work without retaining the account lock across the
    /// Windows dialog or device confirmation.
    pub(crate) fn onekey_setup(self: &Arc<Self>) -> Result<()> {
        self.queue_hardware(Self::setup_onekey)
    }

    pub(crate) fn import_old_vault(self: &Arc<Self>) -> Result<()> {
        self.queue_hardware(Self::import)
    }

    fn queue_hardware(self: &Arc<Self>, operation: fn(&Self, u64) -> Result<()>) -> Result<()> {
        let user = self.user()?;
        let tasks = self
            .host
            .tasks()
            .map_err(|_| "Secure Messaging worker is unavailable")?;
        if self.hardware_pending.swap(true, Ordering::AcqRel) {
            return Err("Secure Messaging identity setup is already running");
        }
        let shared = self.clone();
        let task = tasks.spawn(move || {
            struct Clear<'a>(&'a AtomicBool);
            impl Drop for Clear<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let pending = Clear(&shared.hardware_pending);
            let result = operation(&shared, user);
            drop(pending);
            shared.report(result.map(|()| "Secure Messaging identity is ready".to_owned()));
        });
        match task {
            Ok(task) => {
                task.detach();
                Ok(())
            }
            Err(_) => {
                self.hardware_pending.store(false, Ordering::Release);
                Err("Cannot schedule Secure Messaging identity setup")
            }
        }
    }

    fn setup_onekey(&self, user: u64) -> Result<()> {
        let secret = onekey::cipher(self.devices, &pcem::onekey_profile_input())?;
        let (_, _, root) = pcem::onekey_vault_key(&secret);
        let now = pcem::now();
        let local = user.to_string();
        let replacement = pcem::Identity::from_onekey(&root, &local, now)
            .map_err(|_| "Cannot derive the OneKey identity")?;
        if self.user()? != user {
            return Err("The signed-in account changed during OneKey setup");
        }
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let mut next = account.state.clone();
        next.replace_identity(replacement, &local, now)
            .map_err(|_| "Cannot install the OneKey identity")?;
        next.shared_identity = true;
        account.save(next)?;
        drop(slot);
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
        account.legacy_status = LegacyVaultStatus::NotFound;
        account.save(next)?;
        drop(slot);
        let _ = self.messaging.invalidate_projections();
        Ok(())
    }

    fn seal(&self, user: u64, channel: u64, text: &str) -> Result<String> {
        // Check the live membership immediately before a group send. The
        // account lock serializes the check with a concurrent trust change.
        let sealed = {
            let mut slot = self.lock();
            let account = self.open(&mut slot, user)?;
            account.seal_composer_text(&channel.to_string(), text, || self.snapshot(user, channel))
        };
        self.members_checked(user, channel, sealed)
    }

    /// Fetches Discord attachment metadata for `(channel, message_id)` using
    /// the per-channel metadata cache and coalescing concurrent workers.
    fn fetch_attachments_cached(
        &self,
        channel: u64,
        message_id: u64,
        force_refresh: bool,
    ) -> Option<Vec<reader::RemoteFile>> {
        if !force_refresh
            && let Some(cached) = self
                .attachment_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(channel, message_id)
        {
            return Some(cached);
        }
        // Coalesce concurrent projection workers hitting the same channel so
        // opening a conversation with N encrypted attachments makes a single
        // Discord API request instead of N.
        let (leader, gate) = {
            let mut cache = self
                .attachment_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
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
            if !force_refresh
                && let Some(cached) = self
                    .attachment_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(channel, message_id)
            {
                return Some(cached);
            }
            return self.fetch_attachments_targeted(channel, message_id);
        }

        struct FlightGuard<'a> {
            cache: &'a Mutex<AttachmentMetaCache>,
            channel: u64,
            gate: Arc<(Mutex<bool>, Condvar)>,
        }
        impl Drop for FlightGuard<'_> {
            fn drop(&mut self) {
                self.cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .in_flight
                    .remove(&self.channel);
                let (done_lock, cvar) = &*self.gate;
                *done_lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                cvar.notify_all();
            }
        }
        let _guard = FlightGuard {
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
            cache.insert_messages(channel, &rows, true);
            if let Some(found) = cache.get(channel, message_id) {
                return Some(found);
            }
        }
        self.fetch_attachments_targeted(channel, message_id)
    }

    fn fetch_attachments_targeted(
        &self,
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
        if envelope_str.starts_with(pcem::ANNOUNCEMENT) {
            return self.project_announcement(channel, message_id, author_id, envelope_str);
        }
        let shown = self.user().ok();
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
            return None;
        };
        let plain = match plain {
            Row::Opened(plain) => plain,
            Row::Misplaced => return Some(toned_row_json(MISPLACED, None, 0, "danger")),
        };
        let row = self.project_opened(channel, message_id, &author, user, &plain)?;
        let previews = self.keys.get(user).is_some_and(|state| state.link_previews);
        Some(if previews { with_link_previews(row) } else { row })
    }

    /// The row of a message `user` opened as `plain`.
    fn project_opened(&self, channel: u64, message_id: u64, author: &str, user: u64, plain: &str) -> Option<String> {
        let content = pcem::attachment::parse(plain).ok()?;
        let Some(bundle) = content.bundle else {
            let text = files::with_stickers(content.text, &content.stickers);
            return Some(row_json(&text, Some(&text), None, 0));
        };
        // Just sealed here by the sender: served from RAM, with no round trip.
        let local = if content.detached.is_none() {
            self.recent_sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(channel, bundle.id(), bundle.root_hash())
                .filter(|files| files.len() == bundle.count())
        } else {
            None
        };
        if let Some(local_files) = local {
            let text = files::with_stickers(content.text, &content.stickers);
            return self.project_sent(channel, message_id, text, local_files);
        }
        // The focused history page can supply loading cards until the
        // attachment worker fetches current metadata for this message.
        let mid = message_id.to_string();
        let history = self.account.try_lock().ok().and_then(|slot| {
            slot.as_ref()
                .filter(|account| account.user == user)
                .and_then(|account| account.history.as_ref())
                .filter(|(cached_channel, _)| *cached_channel == channel)
                .and_then(|(_, rows)| rows.iter().find(|row| row.id == mid))
                .map(|row| row.attachments.clone())
        });
        self.project_files(channel, message_id, author, content.text, &content.stickers, bundle, content.detached, history)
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
    fn check_destination(&self, user: u64, channel: u64) -> Result<()> {
        let mut slot = self.lock();
        let account = self.open(&mut slot, user)?;
        let id = channel.to_string();
        if account.write_failed || account.state.channel_status(&id) != ChannelStatus::On {
            return Err(account.blocked_reason(&id));
        }
        Ok(())
    }

    /// Seals a message the user sends with attachments from Phoenix's
    /// composer: its text and files become one PCAF bundle whose descriptor
    /// is the PCEM body, as the old client sends them.
    fn seal_files(&self, user: u64, channel: u64, text: &str, files: &[FileToSeal]) -> Result<SealedFiles> {
        if self.user()? != user {
            return Err("The signed-in account changed");
        }
        self.check_destination(user, channel)?;
        if files.iter().any(|file| !pcem::attachment::safe_filename(file.name)) {
            return Err("A file name cannot be sent. Rename the file and try again");
        }
        let normalized_mimes: Vec<String> = files
            .iter()
            .map(|file| effective_mime(file.mime, file.name, file.data))
            .collect();
        let pcem_files: Vec<_> = files
            .iter()
            .zip(normalized_mimes.iter())
            .map(|(file, mime)| pcem::attachment::File {
                name: file.name,
                mime: mime.as_str(),
                data: file.data,
                spoiler: file.spoiler,
            })
            .collect();
        let (local, id) = (user.to_string(), channel.to_string());
        let (descriptor, blobs) =
            pcem::attachment::seal(&id, &local, text, &pcem_files).map_err(|error| match error {
                pcem::Error::TooLong => "Encrypted files must total less than 500 MiB",
                _ => "Cannot encrypt these files",
            })?;
        let parsed = pcem::attachment::parse(&descriptor)
            .map_err(|_| "Cannot encrypt these files")?;
        let bundle = parsed.bundle.ok_or("Cannot encrypt these files")?;
        let envelope = {
            let mut slot = self.lock();
            let account = self.open(&mut slot, user)?;
            if let Err(error) = account.check_membership(&id, || self.snapshot(user, channel)) {
                drop(slot);
                return self.members_checked(user, channel, Err(error));
            }
            let mentioned = account
                .state
                .selected(&id)
                .map(|recipients| mentions(text, &local, &recipients))
                .unwrap_or_default();
            account.seal_body(&id, &descriptor, &mentioned)?
        };
        // Skip the plaintext copy entirely when the cache would reject it.
        if parsed.detached.is_none()
            && pcem_files.len() == bundle.count()
            && RecentSentBundles::fits(files.iter().map(|file| file.data.len()))
        {
            let sent: Vec<SentFile> = files
                .iter()
                .zip(normalized_mimes)
                .map(|(file, mime)| {
                    let dims = if mime.starts_with("image/") {
                        pcem::attachment::encoded_image_dimensions(file.data)
                    } else if mime.starts_with("video/") {
                        video_dimensions(file.data)
                    } else {
                        None
                    };
                    SentFile {
                        name: file.name.to_owned(),
                        mime,
                        data: zeroize::Zeroizing::new(file.data.to_vec()),
                        spoiler: file.spoiler,
                        width: dims.map(|(w, _)| w),
                        height: dims.map(|(_, h)| h),
                    }
                })
                .collect();
            self.recent_sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(channel, bundle.id(), bundle.root_hash(), sent);
        }
        Ok(SealedFiles {
            envelope,
            files: blobs.into_iter().enumerate().map(|(index, blob)| (bundle.filename(index), blob)).collect(),
        })
    }

    fn encrypt(&self, user: u64, channel: u64, message: &str) -> Option<String> {
        match self.seal(user, channel, message) {
            Ok(envelope) => Some(envelope),
            Err(error) => {
                self.report(Err(error));
                None
            }
        }
    }

    /// The text Phoenix's message editor starts with for `envelope`, which
    /// the account's own message `message` of `channel` holds. It runs on
    /// Phoenix's UI thread, so it reads the published keys and never takes
    /// the account lock. `None` leaves the envelope in the editor.
    fn editable(&self, user: u64, channel: u64, message: u64, envelope: &str) -> Option<String> {
        let state = self.keys.get(user)?;
        editable_text(&state, &user.to_string(), &channel.to_string(), message, envelope)
    }

    /// The envelope that replaces message `message` of `channel` when the user
    /// saves `text` in Phoenix's message editor.
    fn edit(&self, user: u64, channel: u64, message: u64, text: &str) -> Option<String> {
        match self.seal_edit(user, channel, message, text) {
            Ok(envelope) => Some(envelope),
            Err(error) => {
                self.report(Err(error));
                None
            }
        }
    }

    fn seal_edit(
        &self,
        user: u64,
        channel: u64,
        message: u64,
        text: &str,
    ) -> Result<String> {
        const MISSING: &str = "The message being edited could not be loaded";
        self.check_destination(user, channel)?;
        // The server's copy decides what is being edited: the files it holds
        // and the counter a peer has already seen for this message.
        let page = self
            .messaging
            .fetch(channel, message.checked_sub(1).ok_or(MISSING)?)
            .map_err(|_| MISSING)?;
        let rows: Vec<DiscordMessage> = serde_json::from_str(&page).map_err(|_| MISSING)?;
        let id = message.to_string();
        let original = rows.into_iter().find(|row| row.id == id).ok_or(MISSING)?;
        let sealed = {
            let mut slot = self.lock();
            let account = self.open(&mut slot, user)?;
            account.seal_edit(&channel.to_string(), &original, text, || self.snapshot(user, channel))
        };
        self.members_checked(user, channel, sealed)
    }

    fn poll(&self) {
        let user = match self.user() {
            Ok(user) => user,
            Err(reason) => {
                self.publish_readiness(Err(reason));
                return;
            }
        };
        let local = user.to_string();
        // Only poll the focused conversation plus up to 3 unverified/review
        // channels so large migrated vaults never hit Discord's rate limit.
        let (channels, group, focus) = {
            let mut slot = self.lock();
            let account = match self.open(&mut slot, user) {
                Ok(account) => account,
                Err(reason) => {
                    drop(slot);
                    self.publish_readiness(Err(reason));
                    return;
                }
            };
            // Read after `open`: an account switch clears the previous
            // account's focus, whose chat this account must not fetch.
            let focus = *self.focus.lock().unwrap_or_else(PoisonError::into_inner);
            let state = &account.state;
            // A paused chat waits for Resume, not for keys: it takes no slot.
            let channels = account.pending_history.poll_channels(&state.conversations, focus, |cid| {
                matches!(state.channel_status(cid), ChannelStatus::Unverified | ChannelStatus::NeedsReview)
            });
            let group = focus.filter(|channel| match state.conversations.get(&channel.to_string()) {
                Some(chat) => chat.snapshot.kind == Kind::GroupDm,
                None => self
                    .channels
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(channel)
                    .is_some_and(|meta| meta.group),
            });
            (channels, group, focus)
        };
        self.publish_readiness(Ok(user));
        for channel in channels {
            if let Ok(numeric) = channel.parse() {
                // The open group's members, as a send would check them, so its
                // menu shows a change without one: one request a poll.
                if group == Some(numeric) {
                    let _ = self.refresh_channel_meta(user, numeric);
                }
                self.refresh_channel_history(user, numeric, &channel, &local, true);
            }
        }
        self.publish_composer();
        if let Some(channel) = focus {
            self.publish_composer_menu(channel);
        }
    }

    fn refresh_channel_history(&self, user: u64, channel: u64, channel_id: &str, local: &str, background: bool) -> bool {
        let ticket = {
            let mut slot = self.lock();
            let Some(account) = slot.as_mut().filter(|account| account.user == user) else {
                return false;
            };
            let Some(ticket) = account.pending_history.start(channel, background) else {
                return false;
            };
            ticket
        };
        let messages = reader::fetch_page(|after| self.messaging.fetch(channel, after).ok());
        let same_user = self.user() == Ok(user);
        if same_user && let Some(ref fetched) = messages {
            self.attachment_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert_messages(channel, fetched, true);
        }
        let focused = *self.focus.lock().unwrap_or_else(PoisonError::into_inner) == Some(channel);
        let mut slot = self.lock();
        let Some(account) = slot.as_mut().filter(|account| account.user == user) else {
            return false;
        };
        if !account.pending_history.finish(channel, &ticket) || !same_user {
            return false;
        }
        let Some(messages) = messages else {
            if account.history.as_ref().is_some_and(|(cached, _)| *cached == channel) {
                account.history = None;
            }
            return false;
        };
        // Only a complete, identical page of previously accepted records can
        // reuse verification. Account::save clears it on every state change.
        // The reader still authenticates the individual row before display.
        if focused && !account.write_failed
            && account.history.as_ref().is_some_and(|(cached_channel, accepted)|
                *cached_channel == channel && accepted == &messages)
        {
            return true;
        }
        let known_participants = {
            let channels = self.channels.lock().unwrap_or_else(PoisonError::into_inner);
            account.state.history_participants(channel_id, channels.get(&channel))
        };
        let Some(known_participants) = known_participants else {
            return false;
        };
        let mut next = account.state.clone();
        let (changed, accepted) =
            reader::accept_history(&mut next, local, channel_id, &known_participants, messages);
        // A replacement announcement changes what open_message will trust.
        // Retire even cached rows and in-flight projections on that transition.
        let trust_changed = next.trusted_peers.iter().any(|(id, peer)| {
            peer.key_changed && account.state.trusted_peers.get(id).is_some_and(|old| !old.key_changed)
        });
        let saved = !(changed || account.write_failed) || account.save(next).is_ok();
        if focused && saved {
            account.history = Some((channel, accepted));
        }
        drop(slot);
        if trust_changed {
            let _ = self.messaging.invalidate_projections();
        }
        saved
    }

    fn report(&self, result: Result<String>) {
        let message = match result {
            Ok(message) => message,
            Err(error) => {
                self.host.log(LogLevel::WARN, error);
                error.to_owned()
            }
        };
        *self.feedback.lock().unwrap_or_else(PoisonError::into_inner) = message;
        self.publish();
        let focus = *self.focus.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(channel) = focus {
            self.publish_composer_menu(channel);
        }
    }

    fn publish_composer_menu(&self, channel: u64) {
        let Ok(settings) = self.host.settings() else {
            return;
        };
        let status = self.status(channel);
        let feedback = self
            .feedback
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let meta = self
            .channels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&channel)
            .cloned();
        let user = self.user().ok();
        let slot = self.lock();
        // Only the public recipient rows are needed here. Copying the whole
        // vault also duplicated private keys and the entire replay history.
        let account = slot.as_ref().filter(|account| Some(account.user) == user)
            .map(|account| (account.user, &account.state));
        let name = menu_conversation_name(meta.as_ref(), channel);
        let total = meta.as_ref().map_or(0, |m| m.participants.len());
        let page = {
            let mut pages = self.member_page.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = pages.entry(channel).or_insert(0);
            *entry %= total.div_ceil(MEMBERS_PER_PAGE).max(1);
            *entry
        };
        let owned = Self::composer_rows(account, &channel.to_string(), meta.as_ref(), status, feedback, page);
        drop(slot);
        let mut items: Vec<SettingsItem<'_>> = owned
            .iter()
            .map(|item| match item {
                OwnedItem::Text { title, subtitle } => SettingsItem::Text { title, subtitle },
                OwnedItem::Section { title } => SettingsItem::Section { title, subtitle: "" },
                OwnedItem::Button {
                    id,
                    title,
                    subtitle,
                    label,
                } => SettingsItem::Button {
                    id,
                    title,
                    subtitle,
                    label,
                },
                OwnedItem::Switch {
                    id,
                    title,
                    subtitle,
                    checked,
                } => SettingsItem::Switch {
                    id,
                    title,
                    subtitle,
                    checked: *checked,
                },
            })
            .collect();

        add_display_warning(self.projector_status.load(Ordering::Acquire), &mut items);
        let _ = settings.set_composer_menu(channel, "Secure Messaging", &name, &items);
    }

    fn composer_rows(
        account: Option<(u64, &State)>,
        cid: &str,
        meta: Option<&ChannelMeta>,
        status: ChannelStatus,
        feedback: String,
        page: usize,
    ) -> Vec<OwnedItem> {
        let mut owned = Vec::new();
        if !feedback.is_empty() {
            owned.push(OwnedItem::Text { title: feedback, subtitle: String::new() });
        }
        let Some((user, state)) = account.filter(|_| !matches!(status, ChannelStatus::Locked | ChannelStatus::Failed)) else {
            owned.push(OwnedItem::Text { title: status_text(status).into(), subtitle: String::new() });
            return owned;
        };
        let shown = |fingerprint: &str| {
            pcem::display_fingerprint(fingerprint).unwrap_or_else(|_| fingerprint.to_owned())
        };
        let chat = state.conversations.get(cid);
        let blocked = matches!(status, ChannelStatus::NeedsReview | ChannelStatus::Unverified | ChannelStatus::Paused);
        let checking = chat.is_some_and(|c| {
            c.snapshot.kind == Kind::GroupDm && !meta.is_some_and(|m| m.matches(&c.snapshot))
        });
        let resume = if blocked && !checking { state.resume_id(user, cid) } else { None };
        let subtitle = if status == ChannelStatus::Unverified && resume.is_some() {
            "Review recipients, then resume"
        } else {
            status_text(status)
        };
        owned.push(OwnedItem::Switch {
            id: "encrypt".into(),
            title: "Encrypt".into(),
            subtitle: subtitle.into(),
            // On while protected, even if sending is blocked.
            checked: status != ChannelStatus::Off,
        });
        if status == ChannelStatus::On {
            owned.push(OwnedItem::Button {
                id: "pause".into(),
                title: "Pause sending".into(),
                subtitle: "Protection stays on".into(),
                label: "Pause".into(),
            });
        } else if blocked {
            if !chat.is_some_and(|c| c.protected()) {
                // The host still protects a chat this vault has no setup for.
                owned.push(OwnedItem::Button {
                    id: "setup".into(),
                    title: "Set up encryption".into(),
                    subtitle: String::new(),
                    label: "Set up".into(),
                });
            } else if checking {
                owned.push(OwnedItem::Text {
                    title: "Checking members…".into(),
                    subtitle: String::new(),
                });
            } else if let Some(id) = resume {
                owned.push(OwnedItem::Button {
                    id,
                    title: "Resume sending".into(),
                    subtitle: state.resume_tag(cid).into(),
                    label: "Resume".into(),
                });
            } else {
                owned.push(OwnedItem::Text {
                    title: state.blocked_reason(cid).into(),
                    subtitle: String::new(),
                });
            }
        }

        if let Some(meta) = meta {
            let group = meta.group && chat.is_some();
            let selected = |p: &Participant| {
                chat.is_some_and(|c| c.selected_recipients.iter().any(|r| r.user_id == p.id))
            };
            // Only members still here count when deciding whether someone
            // can be left out. An off group's saved list may include leavers.
            let count = meta.participants.iter().filter(|p| selected(p)).count();
            let total = meta.participants.len();
            if total > 0 {
                let title = if group {
                    format!("Recipients · {count} of {total} selected")
                } else {
                    "Recipients".into()
                };
                owned.push(OwnedItem::Section { title });
            }
            // Page people, not controls. Verify and Leave out stay together.
            let range = member_range(page, total);
            for p in &meta.participants[range.clone()] {
                let name = menu_name(&p.name);
                let chosen = group && selected(p);
                let last = chosen && count == 1;
                let unusable = |title: String, subtitle: String| {
                    if chosen && !last {
                        OwnedItem::Switch { id: format!("recipient:{}", p.id), title, subtitle, checked: true }
                    } else {
                        OwnedItem::Text { title, subtitle }
                    }
                };
                if let Some(candidate) = state.candidate(&p.id) {
                    let changed = state.trusted_peers.contains_key(&p.id);
                    owned.push(OwnedItem::Button {
                        id: verify_id(&p.id, &candidate.identity.fingerprint),
                        title: format!("{name} · {}", if changed { "new key" } else { "not verified" }),
                        subtitle: shown(&candidate.identity.fingerprint),
                        label: "Verify".into(),
                    });
                    if chosen && !last {
                        owned.push(OwnedItem::Button {
                            id: format!("leave:{}", p.id),
                            title: format!("{name} · selected"),
                            subtitle: String::new(),
                            label: "Leave out".into(),
                        });
                    }
                } else if let Some(peer) = state.trusted_peers.get(&p.id) {
                    if peer.key_changed {
                        owned.push(unusable(format!("{name} · key changed"), "Waiting for their new key".into()));
                    } else if group && !last {
                        owned.push(OwnedItem::Switch {
                            id: format!("recipient:{}", p.id),
                            title: name,
                            subtitle: shown(&peer.identity.fingerprint),
                            checked: chosen,
                        });
                    } else {
                        // The last chosen stays until another is: no switch.
                        owned.push(OwnedItem::Text {
                            title: format!("{name} · {}", if last { "only recipient" } else { "verified" }),
                            subtitle: shown(&peer.identity.fingerprint),
                        });
                    }
                } else {
                    owned.push(unusable(format!("{name} · no key yet"), String::new()));
                }
            }
            if let Some(label) = member_more(page, total) {
                owned.push(OwnedItem::Button {
                    id: "page:next".into(),
                    title: format!("{}–{} of {total}", range.start + 1, range.end),
                    subtitle: String::new(),
                    label: label.into(),
                });
            }
        }

        if let Ok(public) = state.identity.public(&user.to_string()) {
            owned.push(OwnedItem::Section { title: "Your key".into() });
            owned.push(OwnedItem::Button {
                id: "announce".into(),
                title: "Fingerprint".into(),
                subtitle: shown(&public.fingerprint),
                label: "Share".into(),
            });
        }
        owned
    }

    fn publish_readiness(&self, readiness: Result<u64>) {
        {
            let mut last = self.settings_readiness.lock().unwrap_or_else(PoisonError::into_inner);
            if *last == Some(readiness) {
                return;
            }
            *last = Some(readiness);
        }
        match readiness {
            Ok(_) => self.publish(),
            Err(reason) => {
                // Said once for each reason: without it nothing but the
                // settings page tells why the lock is missing.
                self.host.log(LogLevel::INFO, reason);
                if let Ok(settings) = self.host.settings() {
                    let _ = settings.publish_page("Secure Messaging", "End-to-end encrypted conversations");
                    let mut items = vec![SettingsItem::Text {
                        title: "Waiting for the secure reader",
                        subtitle: reason,
                    }];
                    add_display_warning(self.projector_status.load(Ordering::Acquire), &mut items);
                    let _ = settings.set_items(&items);
                }
            }
        }
    }

    fn publish(&self) {
        let Ok(settings) = self.host.settings() else {
            return;
        };
        let feedback = self
            .feedback
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let _ = settings.publish_page(
            "Secure Messaging",
            "Use the lock in a DM or group DM to encrypt outgoing messages and attachments and verify recipients.",
        );
        let fingerprint = self.fingerprint().unwrap_or_else(|error| error.to_owned());
        let slot = self.lock();
        let links = slot.as_ref().map(|account| (format!("link_previews:{}", account.user), account.state.link_previews));
        let import_hint = match slot.as_ref().map(|account| &account.legacy_status) {
            Some(LegacyVaultStatus::NeedsHardware(provider)) if provider == "onekey" => {
                "Connect your OneKey to import"
            }
            Some(LegacyVaultStatus::NeedsHardware(_)) => {
                "Confirm with your security key to import"
            }
            _ => {
                "Identity, trusted keys and conversation settings"
            }
        };
        let previews = slot.as_ref().map(|a| (format!("previews:{}", a.user), a.state.notification_previews));
        drop(slot);
        let focus = *self.focus.lock().unwrap_or_else(PoisonError::into_inner);
        let conversation = focus.map(|channel| {
            let status = self.status(channel);
            let channels = self.channels.lock().unwrap_or_else(PoisonError::into_inner);
            let name = menu_conversation_name(channels.get(&channel), channel);
            (status, format!("Last conversation · {name}"))
        });
        let mut items = vec![
            SettingsItem::Section {
                title: "Identity",
                subtitle: "",
            },
            SettingsItem::Text {
                title: "Your fingerprint",
                subtitle: &fingerprint,
            },
            SettingsItem::Button {
                id: "onekey",
                title: "OneKey identity",
                subtitle: "Quit OneKey Desktop, then confirm on the device",
                label: "Set up OneKey",
            },
            SettingsItem::Button {
                id: "import",
                title: "Previous ProtonnCord vault",
                subtitle: import_hint,
                label: "Import keys",
            },
            SettingsItem::Section {
                title: "Links",
                subtitle: "",
            },
            match &links {
                Some((id, checked)) => SettingsItem::Switch {
                    id,
                    title: "Link previews",
                    subtitle: LINK_PREVIEWS_NOTE,
                    checked: *checked,
                },
                None => SettingsItem::Text {
                    title: "Link previews",
                    subtitle: "Waiting for this account's vault",
                },
            },
            SettingsItem::Section {
                title: "Windows notifications",
                subtitle: "",
            },
            self.preview_setting(previews.as_ref()),
        ];
        if conversation.is_some() || !feedback.is_empty() {
            items.push(SettingsItem::Section {
                title: "Activity",
                subtitle: "",
            });
        }
        if let Some((status, name)) = &conversation {
            // Settings has no channel-bound events. Change protection from the
            // lock in the intended DM, where the action carries the channel ID.
            items.push(SettingsItem::Text {
                title: name,
                subtitle: status_text(*status),
            });
        }
        if !feedback.is_empty() {
            items.push(SettingsItem::Text {
                title: "Last action",
                subtitle: &feedback,
            });
        }
        add_display_warning(self.projector_status.load(Ordering::Acquire), &mut items);
        let _ = settings.set_items(&items);
        self.publish_composer();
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

/// The text of `local`'s own message `message` of `channel`, which holds
/// envelope `wire`, as the user wrote it: without the placeholders its files
/// and stickers are drawn with. None for a message `Account::seal_edit` would
/// refuse to change, so the editor never offers text that cannot be saved.
fn editable_text(state: &State, local: &str, channel: &str, message: u64, wire: &str) -> Option<String> {
    let envelope = pcem::Envelope::parse(wire, channel, local).ok()?;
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
    if !state.check_row(&mut input, &envelope) {
        return None;
    }
    let plain = zeroize::Zeroizing::new(state.open_message(local, &input, &envelope).ok()?);
    let content = pcem::attachment::parse(&plain).ok()?;
    content.detached.is_none().then_some(content.text)
}

/// The most of a detached message text drawn in chat. A row is laid out on
/// the UI thread and the host takes no text longer than 64 KiB; the reader
/// saves the whole file.
const MAX_SHOWN_TEXT: usize = 48 * 1024;

/// `full`, or its start and a note when it is longer than a row draws.
fn shown_text(full: &str) -> String {
    if full.len() <= MAX_SHOWN_TEXT {
        return full.to_owned();
    }
    let mut end = MAX_SHOWN_TEXT;
    while !full.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[First 48 KiB shown]", &full[..end])
}

/// A markdown preview has no reliable author, channel or message ID. It may
/// show a label, never the contents of a matching envelope from another row.
fn inline_label(wire: &str) -> Option<String> {
    if !pcem::is_wire(wire) {
        return None;
    }
    Some(if wire.starts_with(pcem::ANNOUNCEMENT) {
        "🔑 Shared a Secure Messaging key"
    } else {
        "🔒 Encrypted message"
    }.to_owned())
}

/// What the link previews switch does, as the old client's "Link and GIF
/// previews" says it.
const LINK_PREVIEWS_NOTE: &str = "Sends the links in messages you open to Discord, which makes their previews";

/// `row` with its links' previews asked for: the host sends the links in
/// its text to Discord's link preview service.
fn with_link_previews(row: String) -> String {
    match serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&row) {
        Ok(mut fields) => {
            fields.insert("link_previews".into(), serde_json::Value::Bool(true));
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
    "⚠️ Not shown: this encrypted message was not written here by this person. It may be a copy of someone else's message.";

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
        Some(plain) => Some(Row::Opened(plain)),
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
) -> Option<zeroize::Zeroizing<String>> {
    let cid = channel.to_string();
    let id = message.to_string();
    let envelope = pcem::Envelope::parse(wire, &cid, author).ok()?;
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
    state.open_message(local, &input, &envelope).ok().map(zeroize::Zeroizing::new)
}

/// Distinguish a misplaced copy from unknown ciphertext for the warning.
/// Never return plaintext found under a different author or channel.
fn opens_elsewhere(state: &State, local: &str, hint: u64, text: &str) -> bool {
    let hint = (hint != 0).then(|| hint.to_string());
    let channels = hint
        .iter()
        .chain(state.conversations.keys().filter(|c| Some(*c) != hint.as_ref()));
    for channel in channels {
        // PCEM2/3 omit the author from the wire, so the signing key picks
        // who to try; PCEM1 names its author.
        let senders = match pcem::Envelope::parse(text, channel, local) {
            Ok(probe) => state.senders(local, probe.fingerprint()),
            Err(_) => std::iter::once(local.to_owned())
                .chain(state.trusted_peers.keys().cloned())
                .collect(),
        };
        for author in &senders {
            let Ok(envelope) = pcem::Envelope::parse(text, channel, author) else {
                continue;
            };
            let input = Incoming {
                channel,
                author,
                message: "0",
                content: text,
                created: envelope.timestamp(),
                edited: None,
            };
            if let Ok(plain) = state.open_message(local, &input, &envelope) {
                drop(zeroize::Zeroizing::new(plain));
                return true;
            }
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

fn menu_conversation_name(meta: Option<&ChannelMeta>, channel: u64) -> String {
    match meta {
        Some(m) if m.group => m
            .name
            .as_deref()
            .map(menu_name)
            .unwrap_or_else(|| format!("Group DM {channel}")),
        Some(m) if m.participants.len() == 1 => menu_name(&m.participants[0].name),
        _ => format!("Conversation {channel}"),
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
    let expected = state
        .candidate(peer)
        .map(|c| c.identity.fingerprint.clone())
        .ok_or("No recent key announcement from that user")?;
    if shown.len() != VERIFY_TAG || !expected.starts_with(shown) {
        return Err("That key changed. Check the new fingerprint, then verify again");
    }
    state.verify(peer, &expected)
}

/// The members a menu's page `page` lists, of `total`.
fn member_range(page: usize, total: usize) -> std::ops::Range<usize> {
    let start = page.saturating_mul(MEMBERS_PER_PAGE).min(total);
    start..start.saturating_add(MEMBERS_PER_PAGE).min(total)
}

/// What the button that turns the page says, where there is more than one
/// page: the last page's goes back to the first.
fn member_more(page: usize, total: usize) -> Option<&'static str> {
    let pages = total.div_ceil(MEMBERS_PER_PAGE);
    (pages > 1).then(|| if page + 1 < pages { "Next" } else { "First" })
}

#[cfg(test)]
mod inline_tests {
    use super::*;

    #[test]
    fn display_failures_preserve_vault_status_and_explain_what_to_check() {
        use protoncord_phoenix_api::{CONFLICT, DENIED, ERROR, OK, UNSUPPORTED};

        let cases = [(UNSUPPORTED, "Check for updates"), (DENIED, "Message display"), (CONFLICT, "Plugins"), (ERROR, "logs")];
        for (status, action) in cases {
            let mut items = vec![SettingsItem::Text { title: "Waiting", subtitle: "Opening vault" }];
            add_display_warning(status, &mut items);
            assert!(matches!(items.as_slice(), [
                SettingsItem::Text { title, subtitle },
                SettingsItem::Text { title: "Waiting", subtitle: "Opening vault" },
            ] if title.contains("Encrypted messages") && subtitle.contains(action)));
        }

        let mut ready = vec![SettingsItem::Section { title: "Identity", subtitle: "" }];
        add_display_warning(OK, &mut ready);
        assert!(matches!(ready.as_slice(), [SettingsItem::Section { title: "Identity", .. }]));
    }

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
            Some("🔑 Shared a Secure Messaging key"));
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
    fn a_long_detached_text_is_cut_at_a_character() {
        assert_eq!(shown_text("short"), "short");
        let long = "é".repeat(MAX_SHOWN_TEXT);
        let shown = shown_text(&long);
        assert!(shown.len() <= MAX_SHOWN_TEXT + 32);
        assert!(shown.ends_with("\n[First 48 KiB shown]"));
        assert!(shown.starts_with("éé"));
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
    fn history_polls_rotate_without_spending_a_review_slot_on_focus() {
        let mut requests = HistoryRequests::default();
        let mut chats: BTreeMap<_, _> = (1..=8).map(|id| (id.to_string(), ())).collect();
        let ids = |values: &[u64]| values.iter().map(u64::to_string).collect::<BTreeSet<_>>();
        let review = |id: &str| id != "4";
        assert_eq!(requests.poll_channels(&chats, Some(2), review), ids(&[1, 2, 3, 5]));
        chats.remove("5");
        assert_eq!(requests.poll_channels(&chats, Some(2), review), ids(&[2, 6, 7, 8]));
        assert_eq!(requests.poll_channels(&chats, None, review), ids(&[1, 2, 3]));
        assert_eq!(requests.poll_channels(&chats, Some(9), |_| false), ids(&[9]));
        assert_eq!(requests.poll_channels(&chats, None, |id| id == "1"), ids(&[1]));
    }

    #[test]
    fn late_history_reply_cannot_replace_or_clear_the_readers_page() {
        let mut requests = HistoryRequests::default();
        let poll = requests.start(17, true).unwrap();
        let reader = requests.start(17, false).unwrap();
        let other_chat = requests.start(18, true).unwrap();
        assert!(!requests.finish(17, &poll));
        assert!(requests.start(17, true).is_none());
        assert!(requests.finish(18, &other_chat));
        assert!(requests.finish(17, &reader));
        let next = requests.start(17, true).unwrap();
        assert!(!requests.finish(17, &reader));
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
    }

    #[test]
    fn member_pages_go_round() {
        assert_eq!((member_range(0, 0), member_more(0, 0)), (0..0, None));
        assert_eq!((member_range(0, 4), member_more(0, 4)), (0..4, None));
        assert_eq!((member_range(0, 9), member_more(0, 9)), (0..4, Some("Next")));
        assert_eq!((member_range(1, 9), member_more(1, 9)), (4..8, Some("Next")));
        assert_eq!((member_range(2, 9), member_more(2, 9)), (8..9, Some("First")));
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
        cache.clear();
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
                feedback: Mutex::new(String::new()),
                settings_readiness: Mutex::new(None),
                hardware_pending: AtomicBool::new(false),
                projector_status: AtomicI32::new(protoncord_phoenix_api::UNSUPPORTED),
                preview_status: AtomicI32::new(protoncord_phoenix_api::UNSUPPORTED),
                focus: Mutex::new(None),
                member_page: Mutex::new(BTreeMap::new()),
                channels: Mutex::new(BTreeMap::new()),
                attachment_cache: Mutex::new(AttachmentMetaCache::default()),
                recent_sent: Mutex::new(RecentSentBundles::default()),
                files: Mutex::new(files::FileJobs::default()),
                files_ready: Condvar::new(),
                announced: Mutex::new(keycard::Announcements::default()),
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
        if self
            .shared
            .messaging
            .set_file_sealer(move |user, channel, text, files| {
                let shared = sealing.upgrade()?;
                match shared.seal_files(user, channel, text, files) {
                    Ok(sealed) => Some(sealed),
                    Err(error) => {
                        shared.report(Err(error));
                        None
                    }
                }
            })
            .is_err()
        {
            self.shared.host.log(
                LogLevel::WARN,
                "This ProtonnCord cannot send attachments in protected conversations",
            );
        }
        let forwarding = Arc::downgrade(&self.shared);
        if self
            .shared
            .messaging
            .set_forwarder(move |user, destination, source| {
                let shared = forwarding.upgrade()?;
                match shared.seal_forward(user, destination, source) {
                    Ok(sealed) => Some(sealed),
                    Err(error) => {
                        shared.report(Err(error));
                        None
                    }
                }
            })
            .is_err()
        {
            self.shared.host.log(
                LogLevel::WARN,
                "This ProtonnCord cannot forward messages into protected conversations",
            );
        }
        let (opening, editing) = (Arc::downgrade(&self.shared), Arc::downgrade(&self.shared));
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
        self.shared.publish_readiness(Err("Opening the account vault…"));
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
        self.shared
            .files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.shared
            .announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        *self.shared.lock() = None;
        self.shared.keys.clear();
        Ok(())
    }
}

export_plugin! {
    type: SecureMessaging,
    id: "protonncord.secure-messaging",
    name: "Secure Messaging",
    version: "0.4.11",
    capabilities: ["messaging", "settings", "tasks", "desktop", "devices"]
}
