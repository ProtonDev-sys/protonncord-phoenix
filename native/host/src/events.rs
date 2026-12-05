//! Gateway events for plugins (`protoncord.events`).
//!
//! Phoenix applies each gateway dispatch through a registry of handlers,
//! one per event name: static `(name, length, handler)` entries in its
//! read-only data, kept twice. A handler is `fn(out, store, &Dispatch,
//! effects)`, where `Dispatch` holds the event's name and its `d` payload
//! as JSON text, and `store` is the client state `MessageStore::get_message`
//! reads. Each handler this module needs is hooked with a stub that hands
//! the dispatch to [`before`] and then runs the handler untouched.
//!
//! `before` runs on whichever thread Phoenix applies the dispatch on, one
//! dispatch after another. It does as little as it can: when a plugin wants
//! the kind, it copies the JSON and, for an edit or a delete, the content
//! Phoenix still holds for the message, and queues them. A thread of the
//! host's turns them into events, and each subscription has a thread of
//! its own that hands them to its plugin in order, so a slow plugin holds
//! up only itself and never Phoenix.

use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use protoncord_phoenix_api::{
    EVENT_CALL_CREATE, EVENT_CHANNEL_DELETE, EVENT_CHANNEL_RECIPIENT_ADD, EVENT_CHANNEL_RECIPIENT_REMOVE,
    EVENT_GUILD_REMOVE, EVENT_LAST, EVENT_MESSAGE_CREATE, EVENT_MESSAGE_DELETE, EVENT_MESSAGE_UPDATE,
    EVENT_PRESENCE_UPDATE, EVENT_PREVIOUS_KNOWN, EVENT_READ_STATE, EVENT_RELATIONSHIP_ADD,
    EVENT_RELATIONSHIP_REMOVE, EVENT_TYPING_START, EVENT_VOICE_STATE, EventV1, PcStr, event_bit,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::c_void,
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

/// The gateway events plugins can subscribe to, by Discord's names, and
/// the kind each is delivered as. Some share a handler in Phoenix
/// (`MESSAGE_DELETE` and `MESSAGE_DELETE_BULK`).
const EVENTS: [(&str, u32); 15] = [
    ("MESSAGE_CREATE", EVENT_MESSAGE_CREATE),
    ("MESSAGE_UPDATE", EVENT_MESSAGE_UPDATE),
    ("MESSAGE_DELETE", EVENT_MESSAGE_DELETE),
    ("MESSAGE_DELETE_BULK", EVENT_MESSAGE_DELETE),
    ("TYPING_START", EVENT_TYPING_START),
    ("PRESENCE_UPDATE", EVENT_PRESENCE_UPDATE),
    ("RELATIONSHIP_ADD", EVENT_RELATIONSHIP_ADD),
    ("RELATIONSHIP_REMOVE", EVENT_RELATIONSHIP_REMOVE),
    ("GUILD_DELETE", EVENT_GUILD_REMOVE),
    ("CHANNEL_RECIPIENT_ADD", EVENT_CHANNEL_RECIPIENT_ADD),
    ("CHANNEL_RECIPIENT_REMOVE", EVENT_CHANNEL_RECIPIENT_REMOVE),
    ("CHANNEL_DELETE", EVENT_CHANNEL_DELETE),
    ("VOICE_STATE_UPDATE", EVENT_VOICE_STATE),
    ("CALL_CREATE", EVENT_CALL_CREATE),
    ("MESSAGE_ACK", EVENT_READ_STATE),
];

const SITES: [&str; 15] = [
    "event_message_create",
    "event_message_update",
    "event_message_delete",
    "event_message_delete_bulk",
    "event_typing_start",
    "event_presence_update",
    "event_relationship_add",
    "event_relationship_remove",
    "event_guild_delete",
    "event_channel_recipient_add",
    "event_channel_recipient_remove",
    "event_channel_delete",
    "event_voice_state_update",
    "event_call_create",
    "event_message_ack",
];

pub(crate) const TWEAK: Tweak = Tweak { title: "Gateway events", sites: &SITES, find, check, install };

/// The most JSON one dispatch may carry to plugins; larger ones arrive
/// without it.
const LARGEST_JSON: usize = 4 << 20;
/// Dispatches waiting for the host's thread, and events waiting for one
/// plugin's: past these, new ones are dropped and counted.
const QUEUED: usize = 8192;
const QUEUED_PER_PLUGIN: usize = 4096;
/// At most this many notifications a plugin may show within `BURST_WINDOW`.
const BURST: usize = 5;
const BURST_WINDOW: Duration = Duration::from_secs(10);

/// `Message` in Phoenix's store (see `projection.rs`).
const MESSAGE_AUTHOR: usize = 0x1c0; // Arc<User>; the user's ID at +0x50
const MESSAGE_CONTENT: usize = 0x1c8; // Arc<str>: [ArcInner pointer, length]
const MESSAGE_ID: usize = 0x1d8;
const MESSAGE_CHANNEL: usize = 0x1e0;
const ARC_USER_ID: usize = 0x50;
const ARC_DATA: usize = 0x10;

/// What a handler is given: the event's name and its payload.
#[repr(C)]
struct Dispatch {
    name: *const u8,
    name_len: usize,
    data: *const u8,
    data_len: usize,
}

// ---------------------------------------------------------------------------
// Finding and hooking the handlers.

/// The handler each event name has in Phoenix's registry.
fn find(image: &Image) -> Vec<Site> {
    // Every place each name's text starts. Names run into each other, so a
    // name is also found inside longer ones; the entry's length tells.
    let needles: Vec<&[u8]> = EVENTS.iter().map(|(name, _)| name.as_bytes()).collect();
    let texts = image.find_data_all(&needles);
    let pointers: Vec<[u8; 8]> = texts.iter().flatten().map(|hit| hit.to_le_bytes()).collect();
    let flat: Vec<&[u8]> = pointers.iter().map(|bytes| &bytes[..]).collect();
    let mut entries = image.find_data_all(&flat).into_iter();
    // Each name's handlers, with where their entries are.
    let candidates: Vec<BTreeMap<usize, Vec<usize>>> = EVENTS
        .iter()
        .zip(&texts)
        .map(|((name, _), hits)| {
            let mut handlers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for entry in hits
                .iter()
                .flat_map(|_| entries.next().unwrap_or_default())
                .filter(|&entry| image.read_usize(entry + 8) == Some(name.len()))
            {
                if let Some(handler) = image
                    .read_usize(entry + 16)
                    .filter(|&handler| image.function(handler).is_some_and(|(start, _)| start == handler))
                {
                    handlers.entry(handler).or_default().push(entry);
                }
            }
            handlers
        })
        .collect();
    // The gateway's registry is kept twice; a name can also be in a table
    // of another kind (actions), once. The handler with the most entries is
    // the gateway's.
    let most = |handlers: &BTreeMap<usize, Vec<usize>>| -> Vec<usize> {
        let most = handlers.values().map(Vec::len).max().unwrap_or(0);
        handlers.iter().filter(|(_, entries)| entries.len() == most).map(|(&handler, _)| handler).collect()
    };
    // Where that leaves more than one, the one whose entry sits among the
    // registry's other entries is.
    let registry: Vec<usize> = candidates
        .iter()
        .filter_map(|handlers| match most(handlers)[..] {
            [handler] => handlers.get(&handler),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    let distance = |entry: usize| registry.iter().map(|&other| other.abs_diff(entry)).min().unwrap_or(usize::MAX);
    EVENTS
        .iter()
        .zip(&candidates)
        .map(|((name, _), handlers)| match most(handlers)[..] {
            [handler] => Ok(handler),
            [] => Err(format!("no handler is registered for {name}")),
            ref tied => {
                let near = |handler: &usize| handlers[handler].iter().map(|&entry| distance(entry)).min().unwrap_or(usize::MAX);
                let mut tied = tied.to_vec();
                tied.sort_by_key(near);
                match tied[..] {
                    [first, second, ..] if near(&first) < 0x1000 && near(&second) >= 0x1000 => Ok(first),
                    _ => Err(format!("{} handlers are registered for {name}", tied.len())),
                }
            }
        })
        .collect()
}

/// A handler moves its third argument, the dispatch, aside before anything
/// else reads it.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for (&site, (name, _)) in sites.iter().zip(EVENTS) {
        let code = image.function_code(site).ok_or_else(|| format!("the {name} handler is unreadable"))?;
        let keeps = crate::code::instructions(code, site).take(40).any(|instruction| {
            instruction.mnemonic() == iced_x86::Mnemonic::Mov
                && instruction.op1_kind() == iced_x86::OpKind::Register
                && instruction.op1_register() == iced_x86::Register::R8
        });
        if image.function(site).map(|(start, _)| start) != Some(site) || !keeps {
            return Err(format!("the {name} handler changed"));
        }
    }
    Ok(())
}

const STUBS: usize = 16;
static ORIGINALS: [AtomicUsize; STUBS] = [const { AtomicUsize::new(0) }; STUBS];

macro_rules! stub {
    ($name:ident, $index:literal) => {
        /// Hands the dispatch to `before`, then runs the handler with every
        /// register and stack argument as it was given.
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            std::arch::naked_asm!(
                "push rcx",
                "push rdx",
                "push r8",
                "push r9",
                "sub rsp, 0x28",
                "call {before}",
                "add rsp, 0x28",
                "pop r9",
                "pop r8",
                "pop rdx",
                "pop rcx",
                "jmp qword ptr [rip + {originals} + {offset}]",
                offset = const $index * 8,
                before = sym before,
                originals = sym ORIGINALS,
            )
        }
    };
}

stub!(stub_0, 0);
stub!(stub_1, 1);
stub!(stub_2, 2);
stub!(stub_3, 3);
stub!(stub_4, 4);
stub!(stub_5, 5);
stub!(stub_6, 6);
stub!(stub_7, 7);
stub!(stub_8, 8);
stub!(stub_9, 9);
stub!(stub_10, 10);
stub!(stub_11, 11);
stub!(stub_12, 12);
stub!(stub_13, 13);
stub!(stub_14, 14);
stub!(stub_15, 15);

const STUB_ENTRIES: [unsafe extern "C" fn(); STUBS] = [
    stub_0, stub_1, stub_2, stub_3, stub_4, stub_5, stub_6, stub_7, stub_8, stub_9, stub_10, stub_11, stub_12,
    stub_13, stub_14, stub_15,
];

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // Names sharing a handler hook it once.
    let mut hooked: Vec<usize> = Vec::new();
    for &site in sites {
        if hooked.contains(&site) {
            continue;
        }
        let index = hooked.len();
        let stub = *STUB_ENTRIES.get(index).ok_or("more handlers than stubs")?;
        // SAFETY: the caller guarantees no thread runs the handler; the stub
        // keeps every register and stack argument for the original.
        let original = unsafe { protoncord_hook::hook(image, site, stub as *const () as usize)? };
        ORIGINALS[index].store(original, Ordering::Release);
        hooked.push(site);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// On Phoenix's thread.

/// Every kind some subscription wants, as `event_bit`s.
static WANTED: AtomicU64 = AtomicU64::new(0);

/// A dispatch a plugin wants, as Phoenix was about to apply it.
struct Raw {
    kind: u32,
    data: Vec<u8>,
    /// For edits and deletes: each message's author and content as Phoenix
    /// held them, by message ID.
    previous: Vec<(u64, u64, String)>,
}

struct Queue {
    raw: Mutex<VecDeque<Raw>>,
    ready: Condvar,
    dropped: AtomicU64,
}

fn queue() -> &'static Queue {
    static QUEUE: OnceLock<Queue> = OnceLock::new();
    QUEUE.get_or_init(|| Queue { raw: Mutex::new(VecDeque::new()), ready: Condvar::new(), dropped: AtomicU64::new(0) })
}

/// Called on the thread applying the dispatch, before its handler, with
/// the handler's second and third arguments.
unsafe extern "C" fn before(_out: *mut c_void, store: *const c_void, dispatch: *const Dispatch) {
    let _ = std::panic::catch_unwind(|| {
        let wanted = WANTED.load(Ordering::Acquire);
        if wanted == 0 || dispatch.is_null() {
            return;
        }
        // SAFETY: Phoenix lends the dispatch, its name and its data for the
        // handler's call, which has not started yet.
        let (name, data) = unsafe {
            let dispatch = &*dispatch;
            if dispatch.name.is_null() || dispatch.name_len > 64 || dispatch.data.is_null() {
                return;
            }
            (
                std::slice::from_raw_parts(dispatch.name, dispatch.name_len),
                std::slice::from_raw_parts(dispatch.data, dispatch.data_len),
            )
        };
        let Some(&(_, kind)) = EVENTS.iter().find(|(known, _)| known.as_bytes() == name) else { return };
        // New messages are also read for edits and deletes: Phoenix drops a
        // message the account deleted before Discord's event for it comes.
        let edits = event_bit(EVENT_MESSAGE_UPDATE) | event_bit(EVENT_MESSAGE_DELETE);
        if wanted & event_bit(kind) == 0 && !(kind == EVENT_MESSAGE_CREATE && wanted & edits != 0) {
            return;
        }
        let data = if data.len() <= LARGEST_JSON { data.to_vec() } else { Vec::new() };
        let previous = match kind {
            // SAFETY: the handler's store, on the thread applying to it.
            EVENT_MESSAGE_UPDATE | EVENT_MESSAGE_DELETE => unsafe { held(store, &data) },
            _ => Vec::new(),
        };
        let queue = queue();
        let mut raw = queue.raw.lock().unwrap_or_else(PoisonError::into_inner);
        if raw.len() >= QUEUED {
            queue.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        raw.push_back(Raw { kind, data, previous });
        queue.ready.notify_one();
    });
}

#[derive(serde::Deserialize)]
struct Ids {
    id: Option<String>,
    #[serde(default)]
    ids: Vec<String>,
    channel_id: Option<String>,
}

/// The author and content Phoenix's store holds for the messages an edit
/// or a delete names.
///
/// # Safety
/// `store` must be the store the dispatch is about to be applied to, on
/// the thread applying it.
unsafe fn held(store: *const c_void, data: &[u8]) -> Vec<(u64, u64, String)> {
    let Ok(ids) = serde_json::from_slice::<Ids>(data) else { return Vec::new() };
    let Some(channel) = ids.channel_id.as_deref().and_then(snowflake_str) else { return Vec::new() };
    ids.id
        .iter()
        .chain(&ids.ids)
        .filter_map(|id| snowflake_str(id))
        .take(1000)
        .filter_map(|id| {
            // SAFETY: guaranteed by the caller.
            let message = unsafe { crate::blocked_messages::find_message(store, channel, id)? };
            // SAFETY: a message the store returned stays put while its
            // dispatch is applied; its fields are read where the store's
            // own readers read them, and only if it is the one asked for.
            unsafe { message_text(message, channel, id) }.map(|(author, text)| (id, author, text))
        })
        .collect()
}

/// # Safety
/// `message` must be null or a `Message` in Phoenix's store.
unsafe fn message_text(message: *const u8, channel: u64, id: u64) -> Option<(u64, String)> {
    if message.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller; every field read is plain data or a
    // pointer the message owns.
    unsafe {
        if message.add(MESSAGE_ID).cast::<u64>().read_unaligned() != id
            || message.add(MESSAGE_CHANNEL).cast::<u64>().read_unaligned() != channel
        {
            return None;
        }
        let [arc, length] = message.add(MESSAGE_CONTENT).cast::<[usize; 2]>().read_unaligned();
        let text = if length == 0 {
            String::new()
        } else if arc == 0 || length > 1 << 20 {
            return None;
        } else {
            String::from_utf8_lossy(std::slice::from_raw_parts((arc + ARC_DATA) as *const u8, length)).into_owned()
        };
        let user = message.add(MESSAGE_AUTHOR).cast::<usize>().read_unaligned();
        let author = if user == 0 { 0 } else { ((user + ARC_USER_ID) as *const u64).read_unaligned() };
        Some((author, text))
    }
}

// ---------------------------------------------------------------------------
// On the host's threads.

/// One event, owned, as every subscription to its kind receives it.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Event {
    pub(crate) kind: u32,
    pub(crate) account: u64,
    pub(crate) channel: u64,
    pub(crate) guild: u64,
    pub(crate) user: u64,
    pub(crate) message: u64,
    pub(crate) flags: u32,
    pub(crate) text: String,
    pub(crate) previous: String,
    pub(crate) json: Arc<str>,
}

/// Hands one event to a plugin; `None` once the plugin no longer takes any.
pub(crate) type Deliver = Box<dyn Fn(&EventV1) -> Option<()> + Send>;

struct Subscription {
    owner: u64,
    kinds: u64,
    sender: SyncSender<Arc<Event>>,
    dropped: Arc<AtomicU64>,
}

static SUBSCRIPTIONS: RwLock<Vec<Subscription>> = RwLock::new(Vec::new());

/// Whether the handlers are hooked in this Phoenix.
pub(crate) fn installed() -> bool {
    crate::tweaks::status(TWEAK.title).is_ok()
}

/// The permission a kind needs.
pub(crate) fn permission(kind: u32) -> &'static str {
    match kind {
        EVENT_MESSAGE_CREATE | EVENT_MESSAGE_UPDATE | EVENT_MESSAGE_DELETE | EVENT_READ_STATE => "messages:read",
        _ => "account:conversations",
    }
}

/// Every kind in `kinds`.
pub(crate) fn kinds(kinds: u64) -> impl Iterator<Item = u32> {
    (1..=EVENT_LAST).filter(move |&kind| kinds & event_bit(kind) != 0)
}

/// Replaces one plugin generation's subscription.
pub(crate) fn subscribe(owner: u64, kinds: u64, deliver: Deliver) {
    let (sender, receiver) = mpsc::sync_channel::<Arc<Event>>(QUEUED_PER_PLUGIN);
    let dropped = Arc::new(AtomicU64::new(0));
    let spawned = std::thread::Builder::new().name("protoncord-events-plugin".into()).spawn(move || {
        for event in receiver {
            let v1 = EventV1 {
                struct_size: size_of::<EventV1>() as u32,
                kind: event.kind,
                account: event.account,
                channel: event.channel,
                guild: event.guild,
                user: event.user,
                message: event.message,
                flags: event.flags,
                reserved: 0,
                text: PcStr::from_borrowed(&event.text),
                previous: PcStr::from_borrowed(&event.previous),
                json: PcStr::from_borrowed(&event.json),
            };
            if deliver(&v1).is_none() {
                break;
            }
        }
    });
    if spawned.is_err() {
        crate::log("events", "ERROR", "could not start a thread for a plugin's events");
        return;
    }
    start_dispatcher();
    let mut subscriptions = SUBSCRIPTIONS.write().unwrap_or_else(PoisonError::into_inner);
    subscriptions.retain(|subscription| subscription.owner != owner);
    subscriptions.push(Subscription { owner, kinds, sender, dropped });
    update_wanted(&subscriptions);
}

/// Ends one plugin generation's subscription: its thread stops once the
/// event it is handing over returns.
pub(crate) fn revoke(owner: u64) {
    let mut subscriptions = SUBSCRIPTIONS.write().unwrap_or_else(PoisonError::into_inner);
    subscriptions.retain(|subscription| subscription.owner != owner);
    update_wanted(&subscriptions);
}

fn update_wanted(subscriptions: &[Subscription]) {
    let wanted = subscriptions.iter().fold(0, |all, subscription| all | subscription.kinds);
    WANTED.store(wanted, Ordering::Release);
}

fn start_dispatcher() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("protoncord-events".into()).spawn(dispatch);
    });
}

/// Turns queued dispatches into events and hands each to the
/// subscriptions that want its kind, in the order Phoenix applied them.
fn dispatch() {
    let queue = queue();
    let mut names = Names::default();
    let mut reported = Instant::now();
    loop {
        let raw = {
            let mut raw = queue.raw.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(next) = raw.pop_front() {
                    break next;
                }
                raw = queue.ready.wait(raw).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let account = crate::session::account().unwrap_or(0);
        let events = events(&raw, account, &mut names);
        let subscriptions = SUBSCRIPTIONS.read().unwrap_or_else(PoisonError::into_inner);
        for event in events {
            let event = Arc::new(event);
            for subscription in subscriptions.iter().filter(|subscription| subscription.kinds & event_bit(event.kind) != 0) {
                if let Err(TrySendError::Full(_)) = subscription.sender.try_send(Arc::clone(&event)) {
                    subscription.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        if reported.elapsed() > Duration::from_secs(60) {
            reported = Instant::now();
            let behind = queue.dropped.swap(0, Ordering::Relaxed)
                + subscriptions.iter().map(|subscription| subscription.dropped.swap(0, Ordering::Relaxed)).sum::<u64>();
            if behind > 0 {
                crate::log("events", "WARN", &format!("{behind} events were dropped: a plugin fell behind"));
            }
        }
    }
}

/// The most recent messages remembered for their edits and deletes.
const REMEMBERED: usize = 10_000;

/// Names the host has seen, for events that name only an ID, and what the
/// newest messages said.
#[derive(Default)]
struct Names {
    users: HashMap<u64, String>,
    channels: HashMap<u64, String>,
    /// By message ID: its author and text.
    messages: HashMap<u64, (u64, String)>,
    /// The remembered messages, oldest first.
    order: VecDeque<u64>,
}

impl Names {
    fn remember(&mut self, message: u64, author: u64, text: &str) {
        if message == 0 {
            return;
        }
        if self.messages.insert(message, (author, text.to_owned())).is_none() {
            self.order.push_back(message);
        }
        while self.order.len() > REMEMBERED {
            if let Some(old) = self.order.pop_front() {
                self.messages.remove(&old);
            }
        }
    }

    /// What a message said as Phoenix held it before the event, or else as
    /// the host last saw it.
    fn previous<'a>(&'a self, raw: &'a Raw, message: u64) -> Option<(u64, &'a str)> {
        raw.previous
            .iter()
            .find(|(held, _, _)| *held == message)
            .map(|(_, author, text)| (*author, text.as_str()))
            .or_else(|| self.messages.get(&message).map(|(author, text)| (*author, text.as_str())))
    }

    fn learn(&mut self, user: &Value) {
        if let (Some(id), Some(name)) = (snowflake(&user["id"]), display_name(user)) {
            if self.users.len() > 50_000 {
                self.users.clear();
            }
            self.users.insert(id, name);
        }
    }

    fn user(&self, id: u64) -> String {
        self.users.get(&id).cloned().unwrap_or_default()
    }
}

/// The name Discord shows for a user object: its display name, or else its
/// username.
fn display_name(user: &Value) -> Option<String> {
    user["global_name"].as_str().or(user["username"].as_str()).filter(|name| !name.is_empty()).map(str::to_owned)
}

fn snowflake_str(text: &str) -> Option<u64> {
    text.parse().ok().filter(|&id| id != 0)
}

fn snowflake(value: &Value) -> Option<u64> {
    value.as_str().and_then(snowflake_str)
}

fn id(value: &Value) -> u64 {
    snowflake(value).unwrap_or(0)
}

/// The events one dispatch becomes.
fn events(raw: &Raw, account: u64, names: &mut Names) -> Vec<Event> {
    let json: Arc<str> = Arc::from(String::from_utf8_lossy(&raw.data));
    let value: Value = serde_json::from_str(&json).unwrap_or(Value::Null);
    let event = |channel: u64, guild: u64, user: u64, message: u64, text: String| Event {
        kind: raw.kind,
        account,
        channel,
        guild,
        user,
        message,
        flags: 0,
        text,
        previous: String::new(),
        json: Arc::clone(&json),
    };
    let channel = id(&value["channel_id"]);
    let guild = id(&value["guild_id"]);
    match raw.kind {
        EVENT_MESSAGE_CREATE => {
            names.learn(&value["author"]);
            let text = value["content"].as_str().unwrap_or_default().to_owned();
            let (author, message) = (id(&value["author"]["id"]), id(&value["id"]));
            names.remember(message, author, &text);
            vec![event(channel, guild, author, message, text)]
        }
        EVENT_MESSAGE_UPDATE => {
            let message = id(&value["id"]);
            let mut update = event(channel, guild, id(&value["author"]["id"]), message, String::new());
            if let Some((author, text)) = names.previous(raw, message) {
                update.flags |= EVENT_PREVIOUS_KNOWN;
                update.previous = text.to_owned();
                if update.user == 0 {
                    update.user = author;
                }
            }
            // An update without content (an embed resolving) leaves the text.
            update.text = value["content"].as_str().map_or_else(|| update.previous.clone(), str::to_owned);
            if update.flags & EVENT_PREVIOUS_KNOWN != 0 || value.get("content").is_some() {
                names.remember(message, update.user, &update.text);
            }
            vec![update]
        }
        EVENT_MESSAGE_DELETE => {
            let ids = value["ids"].as_array().map_or_else(|| vec![id(&value["id"])], |ids| ids.iter().map(id).collect());
            ids.into_iter()
                .filter(|&message| message != 0)
                .map(|message| {
                    let mut delete = event(channel, guild, 0, message, String::new());
                    if let Some((author, text)) = names.previous(raw, message) {
                        delete.flags |= EVENT_PREVIOUS_KNOWN;
                        delete.user = author;
                        delete.previous = text.to_owned();
                    }
                    names.messages.remove(&message);
                    delete
                })
                .collect()
        }
        EVENT_TYPING_START => {
            names.learn(&value["member"]["user"]);
            vec![event(channel, guild, id(&value["user_id"]), 0, String::new())]
        }
        EVENT_PRESENCE_UPDATE => {
            let status = value["status"].as_str().unwrap_or_default().to_owned();
            vec![event(0, guild, id(&value["user"]["id"]), 0, status)]
        }
        EVENT_RELATIONSHIP_ADD => {
            names.learn(&value["user"]);
            let user = snowflake(&value["id"]).unwrap_or_else(|| id(&value["user"]["id"]));
            vec![event(0, 0, user, 0, names.user(user))]
        }
        EVENT_RELATIONSHIP_REMOVE => {
            let user = id(&value["id"]);
            vec![event(0, 0, user, 0, names.user(user))]
        }
        EVENT_GUILD_REMOVE => vec![event(0, id(&value["id"]), 0, 0, String::new())],
        EVENT_CHANNEL_RECIPIENT_ADD | EVENT_CHANNEL_RECIPIENT_REMOVE => {
            names.learn(&value["user"]);
            let user = id(&value["user"]["id"]);
            vec![event(channel, 0, user, 0, names.user(user))]
        }
        EVENT_CHANNEL_DELETE => {
            let channel = id(&value["id"]);
            let name = value["name"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| names.channels.get(&channel).cloned())
                .unwrap_or_default();
            vec![event(channel, guild, 0, 0, name)]
        }
        EVENT_VOICE_STATE => {
            names.learn(&value["member"]["user"]);
            let user = id(&value["user_id"]);
            vec![event(channel, guild, user, 0, names.user(user))]
        }
        EVENT_CALL_CREATE => vec![event(channel, 0, 0, id(&value["message_id"]), String::new())],
        EVENT_READ_STATE => vec![event(channel, 0, 0, id(&value["message_id"]), String::new())],
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Notifications.

/// The tray icon notifications are shown from; Questify has its own.
const NOTIFY_ICON: u32 = 0x4556_4e54;

/// Shows a notification for a plugin and plays a sound of Windows' own.
/// Under a test it is only logged: a notification shows on the user's
/// desktop, not the test's.
pub(crate) fn notify(owner: u64, plugin: &str, title: &str, body: &str, sound: &str, volume: u32) -> Result<(), i32> {
    static SHOWN: Mutex<BTreeMap<u64, VecDeque<Instant>>> = Mutex::new(BTreeMap::new());
    if title.len() > 256 || body.len() > 4096 || sound.len() > 64 {
        return Err(protoncord_phoenix_api::INVALID_ARGUMENT);
    }
    {
        let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
        let times = shown.entry(owner).or_default();
        while times.front().is_some_and(|time| time.elapsed() > BURST_WINDOW) {
            times.pop_front();
        }
        if times.len() >= BURST {
            return Err(protoncord_phoenix_api::CONFLICT);
        }
        times.push_back(Instant::now());
    }
    let path = if volume > 0 {
        Some(crate::quests::sound_file(sound).ok_or(protoncord_phoenix_api::NOT_FOUND)?)
    } else {
        None
    };
    if std::env::var_os("PROTONCORD_TEST_INPUT").is_some() {
        crate::log(
            "events",
            "INFO",
            &format!("{plugin} showed a notification ({} characters){}", title.len() + body.len(), if path.is_some() { " with a sound" } else { "" }),
        );
        return Ok(());
    }
    crate::window::balloon(NOTIFY_ICON, "ProtonnCord", title, body).map_err(|_| protoncord_phoenix_api::ERROR)?;
    if let Some(path) = path {
        play(&path);
    }
    Ok(())
}

fn play(path: &std::path::Path) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).chain([0]).collect();
    // SAFETY: the path is NUL-terminated and Windows copies it before returning.
    unsafe { PlaySoundW(wide.as_ptr(), std::ptr::null_mut(), SND_ASYNC | SND_FILENAME | SND_NODEFAULT) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(kind: u32, json: &str, previous: Vec<(u64, u64, String)>) -> Raw {
        Raw { kind, data: json.as_bytes().to_vec(), previous }
    }

    #[test]
    fn a_message_becomes_one_event_with_its_author_and_text() {
        let mut names = Names::default();
        let json = r#"{"id":"30","channel_id":"20","guild_id":"10","author":{"id":"40","username":"ann","global_name":"Ann"},"content":"hi there"}"#;
        let events = events(&raw(EVENT_MESSAGE_CREATE, json, Vec::new()), 7, &mut names);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!((event.account, event.channel, event.guild, event.user, event.message), (7, 20, 10, 40, 30));
        assert_eq!(event.text, "hi there");
        assert_eq!(event.flags, 0);
        assert_eq!(&*event.json, json);
        assert_eq!(names.user(40), "Ann");
    }

    #[test]
    fn an_edit_carries_what_the_message_said_before() {
        let mut names = Names::default();
        let json = r#"{"id":"30","channel_id":"20","content":"new"}"#;
        let events = super::events(&raw(EVENT_MESSAGE_UPDATE, json, vec![(30, 40, "old".into())]), 7, &mut names);
        assert_eq!(events[0].previous, "old");
        assert_eq!(events[0].text, "new");
        assert_eq!(events[0].user, 40);
        assert_eq!(events[0].flags, EVENT_PREVIOUS_KNOWN);
        // An update without content keeps the text it had.
        let events = super::events(&raw(EVENT_MESSAGE_UPDATE, r#"{"id":"30","channel_id":"20"}"#, vec![(30, 40, "old".into())]), 7, &mut names);
        assert_eq!(events[0].text, "old");
        // One neither Phoenix nor the host had says so.
        let events = super::events(&raw(EVENT_MESSAGE_UPDATE, json, Vec::new()), 7, &mut Names::default());
        assert_eq!((events[0].flags, events[0].previous.as_str()), (0, ""));
    }

    #[test]
    fn a_bulk_delete_is_one_event_a_message() {
        let mut names = Names::default();
        let json = r#"{"ids":["1","2","3"],"channel_id":"20","guild_id":"10"}"#;
        let events = events(&raw(EVENT_MESSAGE_DELETE, json, vec![(2, 40, "kept".into())]), 7, &mut names);
        assert_eq!(events.iter().map(|event| event.message).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(events[1].previous, "kept");
        assert_eq!(events[1].user, 40);
        assert_eq!(events[0].flags, 0);
        assert!(events.iter().all(|event| event.channel == 20 && event.guild == 10));
    }

    #[test]
    fn messages_seen_arrive_are_remembered_for_their_edits_and_deletes() {
        let mut names = Names::default();
        let create = r#"{"id":"30","channel_id":"20","author":{"id":"40","username":"ann"},"content":"first"}"#;
        events(&raw(EVENT_MESSAGE_CREATE, create, Vec::new()), 7, &mut names);
        let update = r#"{"id":"30","channel_id":"20","content":"second"}"#;
        let edited = events(&raw(EVENT_MESSAGE_UPDATE, update, Vec::new()), 7, &mut names);
        assert_eq!((edited[0].previous.as_str(), edited[0].flags, edited[0].user), ("first", EVENT_PREVIOUS_KNOWN, 40));
        // Phoenix no longer holds a message the account deleted.
        let deleted = events(&raw(EVENT_MESSAGE_DELETE, r#"{"id":"30","channel_id":"20"}"#, Vec::new()), 7, &mut names);
        assert_eq!((deleted[0].previous.as_str(), deleted[0].flags, deleted[0].user), ("second", EVENT_PREVIOUS_KNOWN, 40));
        assert!(names.messages.is_empty());
    }

    #[test]
    fn removals_carry_the_names_seen_before() {
        let mut names = Names::default();
        events(&raw(EVENT_RELATIONSHIP_ADD, r#"{"id":"40","type":1,"user":{"id":"40","username":"bob"}}"#, Vec::new()), 7, &mut names);
        let removed = events(&raw(EVENT_RELATIONSHIP_REMOVE, r#"{"id":"40","type":1}"#, Vec::new()), 7, &mut names);
        assert_eq!((removed[0].user, removed[0].text.as_str()), (40, "bob"));
        let voice = events(&raw(EVENT_VOICE_STATE, r#"{"user_id":"40","channel_id":null,"guild_id":"10"}"#, Vec::new()), 7, &mut names);
        assert_eq!((voice[0].channel, voice[0].guild, voice[0].user), (0, 10, 40));
    }

    #[test]
    fn kinds_need_the_general_permissions() {
        assert_eq!(permission(EVENT_MESSAGE_DELETE), "messages:read");
        assert_eq!(permission(EVENT_READ_STATE), "messages:read");
        assert_eq!(permission(EVENT_TYPING_START), "account:conversations");
        assert_eq!(kinds(event_bit(EVENT_MESSAGE_CREATE) | event_bit(EVENT_VOICE_STATE)).collect::<Vec<_>>(), [1, 12]);
    }

    /// Runs the locator and check, offline, on the installed Phoenix and on
    /// the Windows x64 build kept for offline checks. Skips what is not
    /// on this PC.
    #[test]
    fn finds_the_event_handlers_on_every_windows_build() {
        let installed = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from).or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(|local| std::path::PathBuf::from(local).join(r"DiscordPhoenix\app\Discord.exe"))
        });
        let builds = installed
            .filter(|path| path.is_file())
            .map(|path| ("installed".to_owned(), path))
            .into_iter()
            .chain(protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64"));
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites = find(&image);
            for ((name, _), site) in EVENTS.iter().zip(&sites) {
                eprintln!("{target} {name}: {:x?}", site.clone().map(|site| site - image.base()));
            }
            let sites: Vec<usize> = sites.into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            // The two delete events share a handler.
            assert_eq!(sites[2], sites[3], "{target}");
            let mut distinct = sites.clone();
            distinct.sort_unstable();
            distinct.dedup();
            assert!(distinct.len() <= STUBS, "{target}");
        }
    }
}
