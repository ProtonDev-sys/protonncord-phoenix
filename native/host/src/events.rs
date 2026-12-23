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

use crate::{member_lists as members, sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use protoncord_phoenix_api::{
    EVENT_CALL_CREATE, EVENT_CHANNEL_DELETE, EVENT_CHANNEL_RECIPIENT_ADD, EVENT_CHANNEL_RECIPIENT_REMOVE,
    EVENT_GUILD_REMOVE, EVENT_LAST, EVENT_MESSAGE_CREATE, EVENT_MESSAGE_DELETE, EVENT_MESSAGE_UPDATE,
    EVENT_PRESENCE_UPDATE, EVENT_PREVIOUS_KNOWN, EVENT_READ_STATE, EVENT_READY, EVENT_RELATIONSHIP_ADD,
    EVENT_RELATIONSHIP_REMOVE, EVENT_TYPING_START, EVENT_VOICE_STATE, EventV1, NAMED_CHANNEL, NAMED_GUILD,
    NAMED_USER, PcStr, event_bit,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::c_void,
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};

/// Dispatches the host only learns names from, past every kind plugins get.
const LEARN_GUILD: u32 = 0x100;
const LEARN_CHANNEL: u32 = 0x101;
pub(crate) const LEARN_MEMBERS: u32 = 0x102;
/// A server's member list, read only by `members.rs`.
pub(crate) const LEARN_MEMBER_LIST: u32 = 0x103;

/// The gateway events plugins can subscribe to, by Discord's names, and
/// the kind each is delivered as, then those the host learns names from.
/// Some share a handler in Phoenix (`MESSAGE_DELETE` and
/// `MESSAGE_DELETE_BULK`, `CHANNEL_CREATE` and `CHANNEL_UPDATE`).
const EVENTS: [(&str, u32); 21] = [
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
    ("GUILD_CREATE", LEARN_GUILD),
    ("GUILD_UPDATE", LEARN_GUILD),
    ("CHANNEL_CREATE", LEARN_CHANNEL),
    ("CHANNEL_UPDATE", LEARN_CHANNEL),
    ("GUILD_MEMBERS_CHUNK", LEARN_MEMBERS),
    ("GUILD_MEMBER_LIST_UPDATE", LEARN_MEMBER_LIST),
];

const SITES: [&str; 21] = [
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
    "event_guild_create",
    "event_guild_update",
    "event_channel_create",
    "event_channel_update",
    "event_guild_members_chunk",
    "event_guild_member_list_update",
];

pub(crate) fn event_needles() -> impl Iterator<Item = &'static [u8]> {
    EVENTS.iter().map(|(name, _)| name.as_bytes())
}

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

/// Offset of UTF-8 bytes inside `ArcInner<str>`.
const ARC_DATA: usize = 0x10;

/// What a handler is given: the event's name and its payload.
#[repr(C)]
pub(crate) struct Dispatch {
    pub(crate) name: *const u8,
    pub(crate) name_len: usize,
    pub(crate) data: *const u8,
    pub(crate) data_len: usize,
}

/// A gateway handler in Phoenix's registry: `fn(out, store, &Dispatch,
/// effects) -> out`, `out` being its `Result<(), Error>`.
pub(crate) type Handler = unsafe extern "C" fn(*mut u64, *const c_void, *const Dispatch, *mut c_void) -> *mut u64;

// ---------------------------------------------------------------------------
// Finding and hooking the handlers.

/// The handler each event name has in Phoenix's registry.
fn find(image: &Image) -> Vec<Site> {
    let names: Vec<&str> = EVENTS.iter().map(|(name, _)| *name).collect();
    locate(image, &names)
}

/// The handler each of `names` has in Phoenix's registry.
pub(crate) fn locate(image: &Image, names: &[&str]) -> Vec<Site> {
    // Every place each name's text starts. Names run into each other, so a
    // name is also found inside longer ones; the entry's length tells.
    let needles: Vec<&[u8]> = names.iter().map(|name| name.as_bytes()).collect();
    let texts = image.find_data_all(&needles);
    let pointers: Vec<[u8; 8]> = texts.iter().flatten().map(|hit| hit.to_le_bytes()).collect();
    let flat: Vec<&[u8]> = pointers.iter().map(|bytes| &bytes[..]).collect();
    let mut entries = image.find_data_all(&flat).into_iter();
    // Each name's handlers, with where their entries are.
    let candidates: Vec<BTreeMap<usize, Vec<usize>>> = names
        .iter()
        .zip(&texts)
        .map(|(name, hits)| {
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
    names
        .iter()
        .zip(&candidates)
        .map(|(name, handlers)| match most(handlers)[..] {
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

const STUBS: usize = 24;
static ORIGINALS: [AtomicUsize; STUBS] = [const { AtomicUsize::new(0) }; STUBS];
/// The original handler of each of `EVENTS`, once hooked.
static HANDLERS: [AtomicUsize; EVENTS.len()] = [const { AtomicUsize::new(0) }; EVENTS.len()];

/// Phoenix's own handler for the dispatch named `name`, to hand it one of
/// the host's (see `local_messages.rs`), without the hook.
pub(crate) fn handler(name: &str) -> Option<Handler> {
    let at = EVENTS.iter().position(|(known, _)| *known == name)?;
    let address = HANDLERS[at].load(Ordering::Acquire);
    // SAFETY: a handler Phoenix's registry names, whose signature is `Handler`.
    (address != 0).then(|| unsafe { std::mem::transmute::<usize, Handler>(address) })
}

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
stub!(stub_16, 16);
stub!(stub_17, 17);
stub!(stub_18, 18);
stub!(stub_19, 19);
stub!(stub_20, 20);
stub!(stub_21, 21);
stub!(stub_22, 22);
stub!(stub_23, 23);

const STUB_ENTRIES: [unsafe extern "C" fn(); STUBS] = [
    stub_0, stub_1, stub_2, stub_3, stub_4, stub_5, stub_6, stub_7, stub_8, stub_9, stub_10, stub_11, stub_12,
    stub_13, stub_14, stub_15, stub_16, stub_17, stub_18, stub_19, stub_20, stub_21, stub_22, stub_23,
];

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // Names sharing a handler hook it once.
    let mut hooked: Vec<usize> = Vec::new();
    for (position, &site) in sites.iter().enumerate() {
        if let Some(index) = hooked.iter().position(|&other| other == site) {
            HANDLERS[position].store(ORIGINALS[index].load(Ordering::Acquire), Ordering::Release);
            continue;
        }
        let index = hooked.len();
        let stub = *STUB_ENTRIES.get(index).ok_or("more handlers than stubs")?;
        // SAFETY: the caller guarantees no thread runs the handler; the stub
        // keeps every register and stack argument for the original.
        let original = unsafe { protoncord_hook::hook(image, site, stub as *const () as usize)? };
        ORIGINALS[index].store(original, Ordering::Release);
        HANDLERS[position].store(original, Ordering::Release);
        hooked.push(site);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// On Phoenix's thread.

/// Every kind some subscription wants, as `event_bit`s.
static WANTED: AtomicU64 = AtomicU64::new(0);
/// Whether a plugin has asked for this interface, so names are learned.
static LEARNING: AtomicBool = AtomicBool::new(false);

/// Learns names from every dispatch from now on: a plugin has the
/// interface and may look them up.
pub(crate) fn learn_names() {
    if LEARNING.swap(true, Ordering::AcqRel) {
        return;
    }
    start_dispatcher();
    let _ = std::thread::Builder::new().name("protoncord-events-lists".into()).spawn(read_lists);
}

/// How long the host waits for Phoenix's session before it reads the
/// account's lists.
const SESSION_WAIT: Duration = Duration::from_secs(120);

/// How long to wait before a list Discord did not give is asked for again,
/// in seconds. It limits these, and without them no plugin knows a name
/// until Discord is started again: few tries, far apart.
const LIST_WAITS: &[u64] = &[10, 30, 60, 120, 300];

/// The body `ask` gives, asked again after each of `waits` while Discord
/// says it was asked too often, is at fault itself or cannot be reached. A
/// refusal of the session is final: asking again would only be refused again.
fn until_given(
    waits: &[u64],
    sleep: impl Fn(Duration),
    ask: impl Fn() -> Result<(u32, Vec<u8>), String>,
) -> Result<Vec<u8>, String> {
    let mut waits = waits.iter();
    loop {
        let (error, passing) = match ask() {
            Ok((200..=299, body)) => return Ok(body),
            Ok((status, _)) => (format!("HTTP {status}"), status == 429 || status >= 500),
            Err(error) => (error, true),
        };
        let Some(&wait) = waits.next().filter(|_| passing) else {
            return Err(error);
        };
        crate::log("events", "INFO", &format!("asking for one of the account's lists again in {wait} s: {error}"));
        sleep(Duration::from_secs(wait));
    }
}

/// Reads the account's relationships, servers and private conversations
/// from Discord's API, as `READY` tells Phoenix, and queues them as a
/// `READY` of the host's own: Phoenix applies its `READY` outside the
/// registry, where the host cannot read it.
fn read_lists() {
    let started = Instant::now();
    // The session is found with Phoenix's first request.
    let account = loop {
        if let Some(account) = crate::session::account() {
            break account;
        }
        if started.elapsed() > SESSION_WAIT {
            crate::log("events", "WARN", "no Discord session to read the account's friends and servers with");
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let get = |path: &str| -> Result<Value, String> {
        let body = until_given(LIST_WAITS, std::thread::sleep, || crate::session::api("GET", path, None))
            .map_err(|error| format!("{path}: {error}"))?;
        serde_json::from_slice(&body).map_err(|error| format!("{path}: {error}"))
    };
    let lists = (|| {
        Ok::<_, String>(serde_json::json!({
            "user": {"id": account.to_string()},
            "relationships": get("/users/@me/relationships")?,
            "guilds": get("/users/@me/guilds?limit=200")?,
            "private_channels": get("/users/@me/channels")?,
        }))
    })();
    match lists {
        Ok(lists) => {
            let queue = queue();
            queue.raw.lock().unwrap_or_else(PoisonError::into_inner).push_back(Raw {
                kind: EVENT_READY,
                data: lists.to_string().into_bytes(),
                previous: Vec::new(),
            });
            queue.ready.notify_one();
        }
        Err(error) => crate::log("events", "WARN", &format!("could not read the account's friends and servers: {error}")),
    }
}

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
/// The client state the last dispatch was applied to. Phoenix keeps one
/// for each signed-in account, and `members.rs` reads servers and members
/// from them.
static STORE: AtomicUsize = AtomicUsize::new(0);
/// The most accounts' client states kept.
const MOST_STORES: usize = 8;
/// Every client state a dispatch has been applied to, one per account; past
/// `MOST_STORES`, the oldest is forgotten.
static STORES: [AtomicUsize; MOST_STORES] = [const { AtomicUsize::new(0) }; MOST_STORES];
static NEXT_STORE: AtomicUsize = AtomicUsize::new(0);

/// The client state the last dispatch was applied to.
fn store() -> Option<usize> {
    Some(STORE.load(Ordering::Acquire)).filter(|&store| store >= 0x10000)
}

/// The first answer `read` gives from the signed-in accounts' client
/// states, the one given the last dispatch first. A server, with its
/// channels, members and roles, is only in the states of accounts in it,
/// and with several signed in the last dispatch may be any one's.
pub(crate) fn from_stores<T>(mut read: impl FnMut(usize) -> Option<T>) -> Option<T> {
    let latest = store();
    if let Some(found) = latest.and_then(&mut read) {
        return Some(found);
    }
    stores().filter(|&store| Some(store) != latest).find_map(read)
}

/// Every client state a dispatch has been applied to.
pub(crate) fn stores() -> impl Iterator<Item = usize> {
    STORES.iter().map(|slot| slot.load(Ordering::Acquire)).filter(|&store| store >= 0x10000)
}

fn remember_store(store: usize) {
    if store < 0x10000 || stores().any(|known| known == store) {
        return;
    }
    let slot = NEXT_STORE.fetch_add(1, Ordering::AcqRel) % MOST_STORES;
    STORES[slot].store(store, Ordering::Release);
}

unsafe extern "C" fn before(_out: *mut c_void, store: *const c_void, dispatch: *const Dispatch, effects: *mut c_void) {
    let address = store as usize;
    if STORE.swap(address, Ordering::AcqRel) != address {
        remember_store(address);
    }
    // SAFETY: the store and effects Phoenix gives this dispatch's handler,
    // on the thread applying it, before the handler has started.
    unsafe { crate::local_messages::apply(address, effects) };
    let _ = std::panic::catch_unwind(|| {
        if !dispatch.is_null() {
            // SAFETY: as below; the handler has not started yet.
            unsafe { note_members(&*dispatch) };
        }
        if !dispatch.is_null() && crate::notifications::ignores_calls() {
            // SAFETY: as below; the handler has not started yet.
            unsafe { ignore_call(&*dispatch) };
        }
        let wanted = WANTED.load(Ordering::Acquire);
        let learning = LEARNING.load(Ordering::Acquire);
        if (wanted == 0 && !learning && !members::watching()) || dispatch.is_null() {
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
        let delivered =
            kind <= EVENT_LAST && (wanted & event_bit(kind) != 0 || (kind == EVENT_MESSAGE_CREATE && wanted & edits != 0));
        // While a plugin may look names up, every dispatch is read for them.
        if !delivered && !learning && !members::wants(kind) {
            return;
        }
        let data = if data.len() <= LARGEST_JSON { data.to_vec() } else { Vec::new() };
        let previous = match kind {
            // SAFETY: the handler's store, on the thread applying to it.
            EVENT_MESSAGE_UPDATE | EVENT_MESSAGE_DELETE if delivered => unsafe { held(store, &data) },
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

/// Whether every event that changes who is in a conversation is seen here.
pub(crate) fn watches_members() -> bool {
    MEMBERS_CHANGE.iter().all(|name| handler(name).is_some())
}

/// The events after which a conversation's members may be others.
const MEMBERS_CHANGE: [&str; 5] =
    ["CHANNEL_CREATE", "CHANNEL_UPDATE", "CHANNEL_DELETE", "CHANNEL_RECIPIENT_ADD", "CHANNEL_RECIPIENT_REMOVE"];

/// Has the member lists the host remembers forget a conversation the
/// dispatch says changed.
///
/// # Safety
/// `dispatch` must be a live dispatch of Phoenix's.
unsafe fn note_members(dispatch: &Dispatch) {
    if dispatch.name.is_null() || dispatch.name_len > 64 || dispatch.data.is_null() {
        return;
    }
    // SAFETY: guaranteed by the caller.
    let name = unsafe { std::slice::from_raw_parts(dispatch.name, dispatch.name_len) };
    if name.starts_with(b"CHANNEL_") && MEMBERS_CHANGE.iter().any(|known| known.as_bytes() == name) {
        // SAFETY: as above.
        crate::session::members_changed(unsafe { std::slice::from_raw_parts(dispatch.data, dispatch.data_len) });
    }
}

/// Keeps a call a plugin ignores from ringing the account: takes the
/// account out of its `ringing` before Phoenix applies it.
///
/// # Safety
/// `dispatch` must be the dispatch Phoenix is about to hand its handler, on
/// the thread applying it.
unsafe fn ignore_call(dispatch: &Dispatch) {
    if dispatch.name.is_null() || dispatch.data.is_null() || dispatch.data_len > LARGEST_JSON {
        return;
    }
    // SAFETY: Phoenix lends the name for the handler's call.
    let name = unsafe { std::slice::from_raw_parts(dispatch.name, dispatch.name_len.min(64)) };
    if name != b"CALL_CREATE" && name != b"CALL_UPDATE" {
        return;
    }
    let Some(account) = crate::session::account() else { return };
    let data = dispatch.data.cast_mut();
    if !writable(data, dispatch.data_len) {
        crate::log("events", "WARN", "a call's text cannot be changed; it rings");
        return;
    }
    // SAFETY: the dispatch's text, received from Discord into memory Phoenix
    // can write, which the handler has not read yet. Its length is kept.
    let json = unsafe { std::slice::from_raw_parts_mut(data, dispatch.data_len) };
    let recipients = |channel: u64| {
        DIRECTORY
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .channels
            .get(&channel)
            .map(|channel| channel.recipients.clone())
            .unwrap_or_default()
    };
    if crate::notifications::unring(json, account, recipients) {
        crate::log("events", "INFO", "kept an ignored call from ringing");
    }
}

/// Whether `len` bytes from `address` are committed memory Phoenix can write.
pub(crate) fn writable(address: *mut u8, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualQuery,
    };
    let mut at = address as usize;
    let end = at.saturating_add(len);
    while at < end {
        // SAFETY: a query about an address; it reads nothing there.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        if unsafe { VirtualQuery(at as *const c_void, &mut info, size) } != size {
            return false;
        }
        if info.State != MEM_COMMIT || (info.Protect != PAGE_READWRITE && info.Protect != PAGE_EXECUTE_READWRITE) {
            return false;
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    true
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
    let layout = crate::projection::message_layout();
    // SAFETY: guaranteed by the caller; every field read is plain data or a
    // pointer the message owns.
    unsafe {
        if message.add(layout.message_id).cast::<u64>().read_unaligned() != id
            || message.add(layout.channel_id).cast::<u64>().read_unaligned() != channel
        {
            return None;
        }
        let [arc, length] = message.add(layout.content).cast::<[usize; 2]>().read_unaligned();
        let text = if length == 0 {
            String::new()
        } else if arc == 0 || length > 1 << 20 {
            return None;
        } else {
            String::from_utf8_lossy(std::slice::from_raw_parts((arc + ARC_DATA) as *const u8, length)).into_owned()
        };
        let user = message.add(layout.author).cast::<usize>().read_unaligned();
        let author = if user == 0 { 0 } else { ((user + layout.user_id) as *const u64).read_unaligned() };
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
    let spawned = std::thread::Builder::new()
        .name("protoncord-events-plugin".into())
        .stack_size(256 * 1024)
        .spawn(move || {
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
    // A subscription made after `READY` gets one at once. The dispatcher
    // takes this lock before it hands out events, so none is missed or
    // doubled.
    if kinds & event_bit(EVENT_READY) != 0 && DIRECTORY.read().unwrap_or_else(PoisonError::into_inner).ready {
        let account = crate::session::account().unwrap_or(0);
        let _ = sender.try_send(Arc::new(Event { kind: EVENT_READY, account, ..Event::default() }));
    }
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

pub(crate) fn start_dispatcher() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("protoncord-events".into())
            .stack_size(256 * 1024)
            .spawn(dispatch);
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
        if members::wants(raw.kind) {
            members::learn(raw.kind, &raw.data);
        }
        let account = crate::session::account().unwrap_or(0);
        // Subscriptions first, then the directory, as `subscribe` takes them.
        let subscriptions = SUBSCRIPTIONS.read().unwrap_or_else(PoisonError::into_inner);
        let events = {
            let mut directory = DIRECTORY.write().unwrap_or_else(PoisonError::into_inner);
            events(&raw, account, &mut names, &mut directory)
        };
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
const REMEMBERED: usize = 2_500;

/// What the newest messages said, for their edits and deletes.
#[derive(Default)]
struct Names {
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
}

/// The most users the directory keeps before it starts again.
const USERS: usize = 50_000;

/// What the host knows of the account's world, from `READY` and every
/// dispatch since: names for events that carry only IDs, and what plugins
/// look up.
#[derive(Default)]
struct Directory {
    users: HashMap<u64, User>,
    channels: HashMap<u64, Channel>,
    guilds: HashMap<u64, Box<str>>,
    /// By server: the hashes of its icon and banner, from its server
    /// object.
    guild_images: HashMap<u64, Images>,
    /// The account's relationships, by user.
    relationships: HashMap<u64, Relationship>,
    /// The voice channel each user is in, by user.
    voice: HashMap<u64, u64>,
    /// Whether `READY` came, so the lists are complete.
    ready: bool,
}

/// One of the account's relationships.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Relationship {
    /// Discord's type: 1 friend, 2 blocked, 3 incoming request, 4 outgoing.
    kind: i64,
    /// Whether the account ignores them.
    ignored: bool,
    /// The nickname the account gave them.
    nickname: Option<String>,
    /// When it began, as Discord gives it (ISO 8601).
    since: Option<String>,
}

#[derive(Clone, Default)]
struct User {
    /// Stored only when it differs from `username`, saving a heap allocation
    /// for every user without a separate display name.
    display_name: Option<Box<str>>,
    username: Box<str>,
    bot: bool,
    /// The hash of the user's avatar; `None` for Discord's default one.
    avatar: Option<String>,
}

/// The hashes of a server's icon and banner, `None` where it has none.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Images {
    icon: Option<String>,
    banner: Option<String>,
}

/// An image hash as Discord gives one: letters, digits and `_`, which
/// `a_` starts for an animated image. Anything else is not kept.
fn image_hash(value: &Value) -> Option<String> {
    let hash = value.as_str()?;
    (!hash.is_empty() && hash.len() <= 64 && hash.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then(|| hash.to_owned())
}

impl User {
    fn name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.username)
    }
}

#[derive(Clone, Default)]
struct Channel {
    name: Box<str>,
    /// Discord's channel type: 1 a DM, 3 a group DM.
    kind: i64,
    guild: u64,
    recipients: Vec<u64>,
}

static DIRECTORY: std::sync::LazyLock<RwLock<Directory>> = std::sync::LazyLock::new(Default::default);

impl Directory {
    /// Learns a user object's names.
    fn learn(&mut self, user: &Value) {
        let Some(id) = snowflake(&user["id"]) else { return };
        let Some(username) = user["username"].as_str() else { return };
        if self.users.len() >= USERS && !self.users.contains_key(&id) {
            self.users.clear();
        }
        let display_name = display_name(user)
            .filter(|name| name != username)
            .map(String::into_boxed_str);
        // A user object without the key, such as some partial ones, keeps
        // what was known.
        let avatar = match user.get("avatar") {
            Some(avatar) => image_hash(avatar),
            None => self.users.get(&id).and_then(|known| known.avatar.clone()),
        };
        self.users.insert(
            id,
            User {
                display_name,
                username: username.into(),
                bot: user["bot"].as_bool() == Some(true),
                avatar,
            },
        );
    }

    /// Learns a channel object, in `guild` or outside any.
    fn learn_channel(&mut self, channel: &Value, guild: u64) {
        let Some(id) = snowflake(&channel["id"]) else { return };
        let mut recipients: Vec<u64> = channel["recipient_ids"].as_array().map_or_else(Vec::new, |ids| ids.iter().map(self::id).collect());
        for user in channel["recipients"].as_array().into_iter().flatten() {
            self.learn(user);
            recipients.push(self::id(&user["id"]));
        }
        recipients.retain(|&user| user != 0);
        recipients.shrink_to_fit();
        let known = self.channels.remove(&id).unwrap_or_default();
        let guild = snowflake(&channel["guild_id"]).unwrap_or(if guild != 0 { guild } else { known.guild });
        let entry = Channel {
            name: channel["name"].as_str().map_or(known.name, Box::<str>::from),
            kind: channel["type"].as_i64().unwrap_or(known.kind),
            guild,
            recipients: if recipients.is_empty() { known.recipients } else { recipients },
        };
        self.channels.insert(id, entry);
    }

    /// Learns a server object: its name, channels and members.
    fn learn_guild(&mut self, guild: &Value) {
        let Some(id) = snowflake(&guild["id"]) else { return };
        if let Some(name) = guild["name"].as_str().or(guild["properties"]["name"].as_str()) {
            self.guilds.insert(id, name.into());
        }
        // `READY`'s servers keep theirs under `properties`.
        let properties = if guild.get("properties").is_some_and(Value::is_object) { &guild["properties"] } else { guild };
        if properties.get("icon").is_some() || properties.get("banner").is_some() {
            let images = Images { icon: image_hash(&properties["icon"]), banner: image_hash(&properties["banner"]) };
            self.guild_images.insert(id, images);
        }
        for channel in guild["channels"].as_array().into_iter().flatten() {
            self.learn_channel(channel, id);
        }
        for member in guild["members"].as_array().into_iter().flatten() {
            self.learn(&member["user"]);
        }
        for state in guild["voice_states"].as_array().into_iter().flatten() {
            self.move_voice(self::id(&state["user_id"]), self::id(&state["channel_id"]));
        }
    }

    /// Records the voice channel a user is in now (0 for none) and returns
    /// the one they were in, if the host saw it.
    fn move_voice(&mut self, user: u64, channel: u64) -> Option<u64> {
        if user == 0 {
            return None;
        }
        if self.voice.len() >= USERS && !self.voice.contains_key(&user) {
            self.voice.clear();
        }
        self.voice.insert(user, channel)
    }

    /// Starts again from `READY`: the account, its friends and blocks, its
    /// servers and its private conversations.
    fn ready(&mut self, ready: &Value) {
        self.relationships.clear();
        self.guilds.clear();
        self.guild_images.clear();
        self.voice.clear();
        self.channels.retain(|_, channel| channel.guild != 0 && !matches!(channel.kind, 1 | 3));
        self.learn(&ready["user"]);
        for user in ready["users"].as_array().into_iter().flatten() {
            self.learn(user);
        }
        for relationship in ready["relationships"].as_array().into_iter().flatten() {
            self.relate(relationship);
        }
        for guild in ready["guilds"].as_array().into_iter().flatten() {
            self.learn_guild(guild);
        }
        for channel in ready["private_channels"].as_array().into_iter().flatten() {
            self.learn_channel(channel, 0);
        }
        self.ready = true;
    }

    /// Learns a relationship object: `{id, type, nickname, user}` or, in
    /// `READY`, `user_id` with the user among its `users`.
    fn relate(&mut self, relationship: &Value) {
        self.learn(&relationship["user"]);
        let user = snowflake(&relationship["id"])
            .or_else(|| snowflake(&relationship["user_id"]))
            .unwrap_or_else(|| id(&relationship["user"]["id"]));
        if user != 0 {
            let nickname = relationship["nickname"].as_str().filter(|name| !name.is_empty()).map(str::to_owned);
            let since = relationship["since"].as_str().filter(|since| !since.is_empty()).map(str::to_owned);
            let ignored = relationship["user_ignored"].as_bool() == Some(true);
            self.relationships.insert(user, Relationship { kind: relationship["type"].as_i64().unwrap_or(0), ignored, nickname, since });
        }
    }

    /// The name the account sees for a user: the nickname it gave them,
    /// their display name, or their username; empty when not known.
    fn user_name(&self, id: u64) -> String {
        self.relationships
            .get(&id)
            .and_then(|relationship| relationship.nickname.as_deref())
            .or_else(|| self.users.get(&id).map(User::name))
            .unwrap_or_default()
            .to_owned()
    }

    /// A conversation's name: its own, or else its recipients' names.
    fn channel_name(&self, id: u64) -> String {
        let Some(channel) = self.channels.get(&id) else { return String::new() };
        if !channel.name.is_empty() {
            return channel.name.as_ref().to_owned();
        }
        let names: Vec<String> =
            channel.recipients.iter().map(|&user| self.user_name(user)).filter(|name| !name.is_empty()).collect();
        names.join(", ")
    }

    /// A conversation's name, a server's channel with its server's.
    fn channel_title(&self, id: u64) -> String {
        let name = self.channel_name(id);
        match self.channels.get(&id).and_then(|channel| self.guilds.get(&channel.guild)) {
            Some(server) if !name.is_empty() => format!("#{name} in {server}"),
            _ => name,
        }
    }

    /// Who is in a voice channel, as far as the host has seen.
    fn in_voice(&self, channel: u64) -> Vec<u64> {
        let mut users: Vec<u64> = self.voice.iter().filter(|&(_, &now)| now == channel).map(|(&user, _)| user).collect();
        users.sort_unstable();
        users
    }

    fn describe(&self, kind: u32, id: u64) -> Option<Value> {
        match kind {
            NAMED_USER => {
                let user = self.users.get(&id);
                let relationship = self.relationships.get(&id);
                if user.is_none() && relationship.is_none() {
                    return None;
                }
                Some(serde_json::json!({
                    "id": id.to_string(),
                    "name": self.user_name(id),
                    "username": user.map(|user| user.username.as_ref()),
                    "bot": user.is_some_and(|user| user.bot),
                    "avatar": user.and_then(|user| user.avatar.as_deref()),
                    "relationship": relationship.map_or(0, |relationship| relationship.kind),
                    "nickname": relationship.and_then(|relationship| relationship.nickname.as_deref()),
                    "since": relationship.and_then(|relationship| relationship.since.as_deref()),
                }))
            }
            NAMED_CHANNEL => {
                let channel = self.channels.get(&id)?;
                Some(serde_json::json!({
                    "id": id.to_string(),
                    "name": self.channel_name(id),
                    "type": channel.kind,
                    "guild": (channel.guild != 0).then(|| channel.guild.to_string()),
                    "recipients": channel.recipients.iter().map(u64::to_string).collect::<Vec<_>>(),
                    "voice": self.in_voice(id).iter().map(u64::to_string).collect::<Vec<_>>(),
                }))
            }
            NAMED_GUILD => {
                let name = self.guilds.get(&id)?;
                let images = self.guild_images.get(&id).cloned().unwrap_or_default();
                Some(serde_json::json!({"id": id.to_string(), "name": name, "icon": images.icon, "banner": images.banner}))
            }
            _ => None,
        }
    }

    fn list(&self, kind: u32) -> Value {
        let mut ids: Vec<u64> = match kind {
            NAMED_USER => self.relationships.keys().copied().collect(),
            NAMED_CHANNEL => {
                self.channels.iter().filter(|(_, channel)| matches!(channel.kind, 1 | 3)).map(|(&id, _)| id).collect()
            }
            NAMED_GUILD => self.guilds.keys().copied().collect(),
            _ => Vec::new(),
        };
        ids.sort_unstable();
        Value::Array(ids.into_iter().filter_map(|id| self.describe(kind, id)).collect())
    }
}

/// What the host knows of a user, conversation or server, as JSON.
/// A conversation's Discord channel type, if the host knows it.
pub(crate) fn channel_kind(id: u64) -> Option<i64> {
    DIRECTORY.read().unwrap_or_else(PoisonError::into_inner).channels.get(&id).map(|channel| channel.kind)
}

/// A user's name and whether they are a bot, if the host has seen them.
pub(crate) fn user(id: u64) -> Option<(String, bool)> {
    let directory = DIRECTORY.read().unwrap_or_else(PoisonError::into_inner);
    let bot = directory.users.get(&id)?.bot;
    Some((directory.user_name(id), bot))
}

/// The account's friends and everyone it has a DM with, by ID and name.
pub(crate) fn people() -> Vec<(u64, String)> {
    const FRIEND: i64 = 1;
    const DM: i64 = 1;
    let directory = DIRECTORY.read().unwrap_or_else(PoisonError::into_inner);
    let friends = directory.relationships.iter().filter(|(_, relationship)| relationship.kind == FRIEND).map(|(&user, _)| user);
    let written_to = directory.channels.values().filter(|channel| channel.kind == DM).flat_map(|channel| channel.recipients.iter().copied());
    let users: std::collections::BTreeSet<u64> = friends.chain(written_to).collect();
    users.into_iter().map(|user| (user, directory.user_name(user))).collect()
}

/// Everyone the account blocked or ignored, by ID and name.
pub(crate) fn blocked() -> Vec<(u64, String)> {
    const BLOCKED: i64 = 2;
    let directory = DIRECTORY.read().unwrap_or_else(PoisonError::into_inner);
    let blocked = directory.relationships.iter().filter(|(_, relationship)| relationship.kind == BLOCKED || relationship.ignored);
    blocked.map(|(&user, _)| (user, directory.user_name(user))).collect()
}

/// The most names asked of Discord one at a time while Phoenix runs.
const MOST_ASKED: usize = 200;

/// The names asked for one at a time: every one there has been, and those
/// still to be asked, each with whether it may be a person and whether it
/// may be a conversation.
#[derive(Default)]
struct Asked {
    ever: HashSet<u64>,
    waiting: Vec<(u64, bool, bool)>,
    working: bool,
    /// When Discord last could not be asked: not again for a while.
    failed: Option<Instant>,
}

/// How long after Discord could not be asked it is asked again.
const ASK_AGAIN: Duration = Duration::from_secs(60);

static ASKED: std::sync::LazyLock<Mutex<Asked>> = std::sync::LazyLock::new(Default::default);

/// Asks Discord once what the person or conversation `id` is called, which
/// nothing Phoenix was sent has said, and calls `known` once it is known.
pub(crate) fn ask_name(id: u64, person: bool, conversation: bool, known: fn()) {
    if !(person || conversation) || crate::session::account().is_none() {
        return;
    }
    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    if asked.failed.is_some_and(|at| at.elapsed() < ASK_AGAIN) || asked.ever.len() >= MOST_ASKED || !asked.ever.insert(id) {
        return;
    }
    asked.waiting.push((id, person, conversation));
    if asked.working {
        return;
    }
    let work = move || {
        let next = || {
            let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
            let next = asked.waiting.pop();
            asked.working = next.is_some();
            next
        };
        while let Some((id, person, conversation)) = next() {
            match name_from_discord(id, person, conversation) {
                Ok(true) => known(),
                Ok(false) => {}
                Err(()) => {
                    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
                    let asked = &mut *asked;
                    asked.failed = Some(Instant::now());
                    asked.ever.remove(&id);
                    for (id, ..) in asked.waiting.drain(..) {
                        asked.ever.remove(&id);
                    }
                }
            }
        }
    };
    asked.working = std::thread::Builder::new().name("protoncord-names".into()).spawn(work).is_ok();
}

/// Whether Discord said who or what `id` is, which the directory then has;
/// an error where it could not be asked.
fn name_from_discord(id: u64, person: bool, conversation: bool) -> Result<bool, ()> {
    const TOO_MANY: u32 = 429;
    let get = |path: String| match crate::session::api("GET", &path, None) {
        Ok((200, body)) => Ok(serde_json::from_slice::<Value>(&body).ok()),
        Ok((TOO_MANY | 500.., _)) | Err(_) => Err(()),
        Ok(_) => Ok(None),
    };
    let directory = || DIRECTORY.write().unwrap_or_else(PoisonError::into_inner);
    if conversation && let Some(channel) = get(format!("/channels/{id}"))? {
        directory().learn_channel(&channel, 0);
        return Ok(true);
    }
    if person && let Some(user) = get(format!("/users/{id}"))? {
        directory().learn(&user);
        return Ok(true);
    }
    Ok(false)
}

/// The conversations the host knows, by ID and name: the account's DMs, its
/// group DMs and the channels of servers, whichever are asked for.
pub(crate) fn conversations(dms: bool, groups: bool, channels: bool) -> Vec<(u64, String)> {
    let directory = DIRECTORY.read().unwrap_or_else(PoisonError::into_inner);
    // Text, voice and announcement channels, stages and forums; no
    // categories or threads.
    let wanted = |kind: i64| match kind {
        1 => dms,
        3 => groups,
        0 | 2 | 5 | 13 | 15 => channels,
        _ => false,
    };
    directory.channels.iter().filter(|(_, channel)| wanted(channel.kind)).map(|(&id, _)| (id, directory.channel_title(id))).collect()
}

/// What a conversation is called where it stands by itself: a server's
/// channel with its server.
pub(crate) fn channel_title(id: u64) -> Option<String> {
    let title = DIRECTORY.read().unwrap_or_else(PoisonError::into_inner).channel_title(id);
    (!title.is_empty()).then_some(title)
}

/// The account's servers, by ID and name.
pub(crate) fn servers() -> Vec<(u64, String)> {
    let directory = DIRECTORY.read().unwrap_or_else(PoisonError::into_inner);
    directory.guilds.iter().map(|(&id, name)| (id, name.as_ref().to_owned())).collect()
}

pub(crate) fn server_name(id: u64) -> Option<String> {
    DIRECTORY.read().unwrap_or_else(PoisonError::into_inner).guilds.get(&id).map(|name| name.as_ref().to_owned())
}

pub(crate) fn lookup(kind: u32, id: u64) -> Option<String> {
    let directory = DIRECTORY.read().unwrap_or_else(PoisonError::into_inner);
    directory.describe(kind, id).map(|found| found.to_string())
}

/// The account's relationships, private conversations or servers, as a
/// JSON array.
pub(crate) fn list(kind: u32) -> String {
    DIRECTORY.read().unwrap_or_else(PoisonError::into_inner).list(kind).to_string()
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
fn events(raw: &Raw, account: u64, names: &mut Names, directory: &mut Directory) -> Vec<Event> {
    let value: Value = serde_json::from_slice(&raw.data).unwrap_or(Value::Null);
    // The host's `READY` is its own reading of the account's lists, which
    // plugins get from `list`.
    let json: Arc<str> = if raw.kind == EVENT_READY { Arc::from("") } else { Arc::from(String::from_utf8_lossy(&raw.data)) };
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
            directory.learn(&value["author"]);
            for user in value["mentions"].as_array().into_iter().flatten() {
                directory.learn(user);
            }
            let text = value["content"].as_str().unwrap_or_default().to_owned();
            let (author, message) = (id(&value["author"]["id"]), id(&value["id"]));
            if author == account {
                crate::notifications::read(channel);
            }
            // Phoenix can apply a message twice: the account's own sent
            // lines arrived twice within a second.
            if message != 0 && names.messages.contains_key(&message) {
                return Vec::new();
            }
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
            directory.learn(&value["member"]["user"]);
            vec![event(channel, guild, id(&value["user_id"]), 0, String::new())]
        }
        EVENT_PRESENCE_UPDATE => {
            directory.learn(&value["user"]);
            let status = value["status"].as_str().unwrap_or_default().to_owned();
            vec![event(0, guild, id(&value["user"]["id"]), 0, status)]
        }
        EVENT_RELATIONSHIP_ADD => {
            directory.relate(&value);
            let user = snowflake(&value["id"]).unwrap_or_else(|| id(&value["user"]["id"]));
            vec![event(0, 0, user, 0, directory.user_name(user))]
        }
        EVENT_RELATIONSHIP_REMOVE => {
            let user = id(&value["id"]);
            let removed = event(0, 0, user, 0, directory.user_name(user));
            directory.relationships.remove(&user);
            vec![removed]
        }
        EVENT_GUILD_REMOVE => {
            let guild = id(&value["id"]);
            let name = directory.guilds.get(&guild).cloned().unwrap_or_default();
            // An outage keeps the server; leaving it does not.
            if value["unavailable"].as_bool() != Some(true) {
                directory.guilds.remove(&guild);
                directory.guild_images.remove(&guild);
            }
            vec![event(0, guild, 0, 0, name.into_string())]
        }
        EVENT_CHANNEL_RECIPIENT_ADD | EVENT_CHANNEL_RECIPIENT_REMOVE => {
            directory.learn(&value["user"]);
            let user = id(&value["user"]["id"]);
            if let Some(group) = directory.channels.get_mut(&channel) {
                group.recipients.retain(|&member| member != user);
                if raw.kind == EVENT_CHANNEL_RECIPIENT_ADD {
                    group.recipients.push(user);
                }
            }
            vec![event(channel, 0, user, 0, directory.user_name(user))]
        }
        EVENT_CHANNEL_DELETE => {
            let channel = id(&value["id"]);
            let name = value["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map_or_else(|| directory.channel_name(channel), str::to_owned);
            directory.channels.remove(&channel);
            vec![event(channel, guild, 0, 0, name)]
        }
        EVENT_VOICE_STATE => {
            directory.learn(&value["member"]["user"]);
            let user = id(&value["user_id"]);
            let mut moved = event(channel, guild, user, 0, directory.user_name(user));
            // Where they were, once the host has seen them change.
            if let Some(before) = directory.move_voice(user, channel) {
                moved.previous = before.to_string();
                moved.flags |= EVENT_PREVIOUS_KNOWN;
            }
            vec![moved]
        }
        EVENT_CALL_CREATE => {
            for state in value["voice_states"].as_array().into_iter().flatten() {
                directory.move_voice(id(&state["user_id"]), id(&state["channel_id"]));
            }
            vec![event(channel, 0, 0, id(&value["message_id"]), String::new())]
        }
        EVENT_READ_STATE => {
            crate::notifications::read(channel);
            vec![event(channel, 0, 0, id(&value["message_id"]), String::new())]
        }
        EVENT_READY => {
            // One the host could not read would look like an account with no
            // friends or servers.
            if !value["user"].is_object() {
                crate::log("events", "WARN", &format!("READY could not be read ({} bytes)", raw.data.len()));
                return Vec::new();
            }
            directory.ready(&value);
            crate::log(
                "events",
                "INFO",
                &format!(
                    "ready: {} relationships, {} servers, {} private conversations",
                    directory.relationships.len(),
                    directory.guilds.len(),
                    directory.channels.values().filter(|channel| matches!(channel.kind, 1 | 3)).count()
                ),
            );
            crate::settings::names_known();
            vec![event(0, 0, 0, 0, String::new())]
        }
        LEARN_GUILD => {
            directory.learn_guild(&value);
            Vec::new()
        }
        LEARN_CHANNEL => {
            directory.learn_channel(&value, 0);
            Vec::new()
        }
        LEARN_MEMBERS => {
            for member in value["members"].as_array().into_iter().flatten() {
                directory.learn(&member["user"]);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Notifications.

/// The tray icon notifications are shown from; Questify has its own.
const NOTIFY_ICON: u32 = 0x4556_4e54;

/// When each plugin, by its generation, showed its latest notifications.
static SHOWN: Mutex<BTreeMap<u64, VecDeque<Instant>>> = Mutex::new(BTreeMap::new());

/// The notifications `owner` showed within the last `BURST_WINDOW`.
fn recent(shown: &mut BTreeMap<u64, VecDeque<Instant>>, owner: u64) -> &mut VecDeque<Instant> {
    let times = shown.entry(owner).or_default();
    while times.front().is_some_and(|time| time.elapsed() > BURST_WINDOW) {
        times.pop_front();
    }
    times
}

/// Whether `owner` may show a notification now. Nothing is counted: only
/// `notify` and `notify_quietly` count one.
pub(crate) fn may_notify(owner: u64) -> bool {
    recent(&mut SHOWN.lock().unwrap_or_else(PoisonError::into_inner), owner).len() < BURST
}

/// Shows a notification for a plugin and plays a sound of Windows' own.
/// Under a test it is only logged: a notification shows on the user's
/// desktop, not the test's.
pub(crate) fn notify(owner: u64, plugin: &str, title: &str, body: &str, sound: &str, volume: u32) -> Result<(), i32> {
    show(owner, plugin, title, body, sound, volume, false)
}

/// As `notify`, with no sound at all, for a notification shown in place of
/// one of Phoenix's own: Phoenix plays its sound for the message itself.
pub(crate) fn notify_quietly(owner: u64, plugin: &str, title: &str, body: &str) -> Result<(), i32> {
    show(owner, plugin, title, body, "", 0, true)
}

fn show(owner: u64, plugin: &str, title: &str, body: &str, sound: &str, volume: u32, quiet: bool) -> Result<(), i32> {
    if title.len() > 256 || body.len() > 4096 || sound.len() > 64 {
        return Err(protoncord_phoenix_api::INVALID_ARGUMENT);
    }
    {
        let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
        let times = recent(&mut shown, owner);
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
    let balloon = if quiet { crate::window::quiet_balloon } else { crate::window::balloon };
    balloon(NOTIFY_ICON, "ProtonnCord", title, body).map_err(|_| protoncord_phoenix_api::ERROR)?;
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

    #[test]
    fn a_list_discord_refuses_is_asked_for_again_a_few_times() {
        let (asked, waited) = (std::cell::Cell::new(0), std::cell::RefCell::new(Vec::new()));
        let ask = |given_on: usize, refusal: u32| {
            asked.set(0);
            waited.borrow_mut().clear();
            until_given(
                &[10, 30],
                |wait| waited.borrow_mut().push(wait.as_secs()),
                || {
                    asked.set(asked.get() + 1);
                    Ok(if asked.get() == given_on { (200, b"lists".to_vec()) } else { (refusal, Vec::new()) })
                },
            )
        };
        assert_eq!(ask(1, 429), Ok(b"lists".to_vec()));
        assert_eq!((asked.get(), waited.borrow().clone()), (1, vec![]));
        assert_eq!(ask(3, 429), Ok(b"lists".to_vec()));
        assert_eq!((asked.get(), waited.borrow().clone()), (3, vec![10, 30]));
        assert_eq!(ask(0, 503), Err("HTTP 503".to_owned()));
        assert_eq!(asked.get(), 3);
        // The session is not taken: asked once, never again.
        assert_eq!(ask(0, 401), Err("HTTP 401".to_owned()));
        assert_eq!((asked.get(), waited.borrow().clone()), (1, vec![]));
    }

    #[test]
    fn asking_whether_a_plugin_may_notify_counts_nothing() {
        let owner = u64::MAX - 0x4556;
        for _ in 0..=BURST {
            assert!(may_notify(owner));
        }
        SHOWN.lock().unwrap().entry(owner).or_default().extend([Instant::now(); BURST]);
        assert!(!may_notify(owner));
        assert!(may_notify(owner - 1));
    }

    /// The host's state while it turns dispatches into events.
    #[derive(Default)]
    struct World {
        names: Names,
        directory: Directory,
    }

    impl World {
        fn on(&mut self, kind: u32, json: &str) -> Vec<Event> {
            self.held(kind, json, Vec::new())
        }

        fn held(&mut self, kind: u32, json: &str, previous: Vec<(u64, u64, String)>) -> Vec<Event> {
            events(&Raw { kind, data: json.as_bytes().to_vec(), previous }, 7, &mut self.names, &mut self.directory)
        }
    }

    #[test]
    fn a_message_becomes_one_event_with_its_author_and_text() {
        let mut world = World::default();
        let json = r#"{"id":"30","channel_id":"20","guild_id":"10","author":{"id":"40","username":"ann","global_name":"Ann"},"content":"hi there"}"#;
        let events = world.on(EVENT_MESSAGE_CREATE, json);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!((event.account, event.channel, event.guild, event.user, event.message), (7, 20, 10, 40, 30));
        assert_eq!(event.text, "hi there");
        assert_eq!(event.flags, 0);
        assert_eq!(&*event.json, json);
        assert_eq!(world.directory.user_name(40), "Ann");
        // The same message applied again is not told twice.
        assert!(world.on(EVENT_MESSAGE_CREATE, json).is_empty());
    }

    #[test]
    fn an_edit_carries_what_the_message_said_before() {
        let mut world = World::default();
        let json = r#"{"id":"30","channel_id":"20","content":"new"}"#;
        let events = world.held(EVENT_MESSAGE_UPDATE, json, vec![(30, 40, "old".into())]);
        assert_eq!(events[0].previous, "old");
        assert_eq!(events[0].text, "new");
        assert_eq!(events[0].user, 40);
        assert_eq!(events[0].flags, EVENT_PREVIOUS_KNOWN);
        // An update without content keeps the text it had.
        let events = world.held(EVENT_MESSAGE_UPDATE, r#"{"id":"30","channel_id":"20"}"#, vec![(30, 40, "old".into())]);
        assert_eq!(events[0].text, "old");
        // One neither Phoenix nor the host had says so.
        let events = World::default().on(EVENT_MESSAGE_UPDATE, json);
        assert_eq!((events[0].flags, events[0].previous.as_str()), (0, ""));
    }

    #[test]
    fn a_bulk_delete_is_one_event_a_message() {
        let json = r#"{"ids":["1","2","3"],"channel_id":"20","guild_id":"10"}"#;
        let events = World::default().held(EVENT_MESSAGE_DELETE, json, vec![(2, 40, "kept".into())]);
        assert_eq!(events.iter().map(|event| event.message).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(events[1].previous, "kept");
        assert_eq!(events[1].user, 40);
        assert_eq!(events[0].flags, 0);
        assert!(events.iter().all(|event| event.channel == 20 && event.guild == 10));
    }

    #[test]
    fn messages_seen_arrive_are_remembered_for_their_edits_and_deletes() {
        let mut world = World::default();
        world.on(EVENT_MESSAGE_CREATE, r#"{"id":"30","channel_id":"20","author":{"id":"40","username":"ann"},"content":"first"}"#);
        let edited = world.on(EVENT_MESSAGE_UPDATE, r#"{"id":"30","channel_id":"20","content":"second"}"#);
        assert_eq!((edited[0].previous.as_str(), edited[0].flags, edited[0].user), ("first", EVENT_PREVIOUS_KNOWN, 40));
        // Phoenix no longer holds a message the account deleted.
        let deleted = world.on(EVENT_MESSAGE_DELETE, r#"{"id":"30","channel_id":"20"}"#);
        assert_eq!((deleted[0].previous.as_str(), deleted[0].flags, deleted[0].user), ("second", EVENT_PREVIOUS_KNOWN, 40));
        assert!(world.names.messages.is_empty());
    }

    #[test]
    fn removals_carry_the_names_seen_before() {
        let mut world = World::default();
        world.on(EVENT_RELATIONSHIP_ADD, r#"{"id":"40","type":1,"since":"2020-01-02T03:04:05+00:00","user":{"id":"40","username":"bob"}}"#);
        let since = Some("2020-01-02T03:04:05+00:00".to_owned());
        assert_eq!(world.directory.relationships.get(&40), Some(&Relationship { kind: 1, ignored: false, nickname: None, since }));
        assert_eq!(world.directory.describe(NAMED_USER, 40).unwrap()["since"], "2020-01-02T03:04:05+00:00");
        let removed = world.on(EVENT_RELATIONSHIP_REMOVE, r#"{"id":"40","type":1}"#);
        assert_eq!((removed[0].user, removed[0].text.as_str()), (40, "bob"));
        assert!(world.directory.relationships.is_empty());
        let voice = world.on(EVENT_VOICE_STATE, r#"{"user_id":"40","channel_id":null,"guild_id":"10"}"#);
        assert_eq!((voice[0].channel, voice[0].guild, voice[0].user, voice[0].text.as_str()), (0, 10, 40, "bob"));
    }

    /// A `READY` as a user account receives it: users listed once, and
    /// relationships and private channels naming them by ID.
    const READY: &str = r#"{
        "user": {"id": "7", "username": "me"},
        "users": [{"id": "40", "username": "bob", "global_name": "Bob", "avatar": "a_0123abcd"}, {"id": "41", "username": "cat", "bot": true, "avatar": null}],
        "relationships": [{"id": "40", "type": 1, "nickname": "Bobby", "user_id": "40"}, {"id": "41", "type": 2, "user_id": "41"}],
        "guilds": [
            {"id": "10", "properties": {"name": "Tea Room", "icon": "f00d", "banner": null}, "channels": [{"id": "11", "type": 2, "name": "general"}],
             "voice_states": [{"user_id": "40", "channel_id": "11"}]},
            {"id": "12", "name": "Old Style", "channels": []}
        ],
        "private_channels": [
            {"id": "20", "type": 1, "recipient_ids": ["40"]},
            {"id": "21", "type": 3, "name": "", "recipient_ids": ["40", "41"]}
        ]
    }"#;

    #[test]
    fn ready_fills_the_directory() {
        let mut world = World::default();
        let ready = world.on(EVENT_READY, READY);
        assert_eq!((ready.len(), ready[0].kind, ready[0].account, &*ready[0].json), (1, EVENT_READY, 7, ""));
        let directory = &world.directory;
        assert!(directory.ready);
        // A friend's nickname comes first.
        assert_eq!(directory.user_name(40), "Bobby");
        assert_eq!(directory.guilds.get(&10).map(Box::as_ref), Some("Tea Room"));
        assert_eq!(directory.guilds.get(&12).map(Box::as_ref), Some("Old Style"));
        assert_eq!(directory.channel_name(11), "general");
        // A group without a name is called by its members.
        assert_eq!(directory.channel_name(21), "Bobby, cat");
        let user: Value = serde_json::from_str(&directory.describe(NAMED_USER, 41).unwrap().to_string()).unwrap();
        assert_eq!((user["name"].as_str(), user["bot"].as_bool(), user["relationship"].as_i64()), (Some("cat"), Some(true), Some(2)));
        let channel = directory.describe(NAMED_CHANNEL, 20).unwrap();
        assert_eq!((channel["type"].as_i64(), channel["recipients"][0].as_str(), channel["guild"].is_null()), (Some(1), Some("40"), true));
        assert_eq!(directory.describe(NAMED_GUILD, 10).unwrap()["name"], "Tea Room");
        // Images by their hashes, `null` where there is none.
        assert_eq!(directory.describe(NAMED_GUILD, 10).unwrap()["icon"], "f00d");
        assert!(directory.describe(NAMED_GUILD, 10).unwrap()["banner"].is_null());
        assert!(directory.describe(NAMED_GUILD, 12).unwrap()["icon"].is_null());
        assert_eq!(directory.describe(NAMED_USER, 40).unwrap()["avatar"], "a_0123abcd");
        assert!(user["avatar"].is_null());
        assert!(directory.describe(NAMED_USER, 99).is_none());
        // The lists: relationships, private conversations, servers.
        let ids = |kind| directory.list(kind).as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(NAMED_USER), ["40", "41"]);
        assert_eq!(ids(NAMED_CHANNEL), ["20", "21"]);
        assert_eq!(ids(NAMED_GUILD), ["10", "12"]);
    }

    #[test]
    fn avatars_are_kept_until_an_object_says_otherwise() {
        let mut directory = Directory::default();
        directory.learn(&serde_json::json!({"id": "5", "username": "five", "avatar": "abc_123"}));
        // A partial user object without the key keeps it.
        directory.learn(&serde_json::json!({"id": "5", "username": "five"}));
        assert_eq!(directory.describe(NAMED_USER, 5).unwrap()["avatar"], "abc_123");
        directory.learn(&serde_json::json!({"id": "5", "username": "five", "avatar": null}));
        assert!(directory.describe(NAMED_USER, 5).unwrap()["avatar"].is_null());
        // A hash that is not one is not kept.
        directory.learn(&serde_json::json!({"id": "5", "username": "five", "avatar": "../x"}));
        assert!(directory.describe(NAMED_USER, 5).unwrap()["avatar"].is_null());
    }

    #[test]
    fn voice_moves_say_where_the_user_was() {
        let mut world = World::default();
        world.on(EVENT_READY, READY);
        assert_eq!(world.directory.describe(NAMED_CHANNEL, 11).unwrap()["voice"], serde_json::json!(["40"]));
        // Someone the host has not seen in voice: it cannot tell.
        let unseen = world.on(EVENT_VOICE_STATE, r#"{"user_id":"41","channel_id":null,"guild_id":"10"}"#);
        assert_eq!((unseen[0].flags, unseen[0].previous.as_str()), (0, ""));
        // Someone seen in no voice channel joins one.
        let joined = world.on(EVENT_VOICE_STATE, r#"{"user_id":"41","channel_id":"11","guild_id":"10"}"#);
        assert_eq!((joined[0].channel, joined[0].previous.as_str(), joined[0].flags), (11, "0", EVENT_PREVIOUS_KNOWN));
        assert_eq!(world.directory.describe(NAMED_CHANNEL, 11).unwrap()["voice"], serde_json::json!(["40", "41"]));
        // Someone leaves the channel they were in.
        let left = world.on(EVENT_VOICE_STATE, r#"{"user_id":"40","channel_id":null,"guild_id":"10"}"#);
        assert_eq!((left[0].channel, left[0].previous.as_str(), left[0].text.as_str()), (0, "11", "Bobby"));
        assert_eq!(world.directory.describe(NAMED_CHANNEL, 11).unwrap()["voice"], serde_json::json!(["41"]));
    }

    #[test]
    fn leaving_and_changes_after_ready_keep_the_directory_current() {
        let mut world = World::default();
        world.on(EVENT_READY, READY);
        // Leaving a server names it once more, then forgets it; an outage
        // keeps it.
        let outage = world.on(EVENT_GUILD_REMOVE, r#"{"id":"10","unavailable":true}"#);
        assert_eq!(outage[0].text, "Tea Room");
        let left = world.on(EVENT_GUILD_REMOVE, r#"{"id":"10"}"#);
        assert_eq!((left[0].guild, left[0].text.as_str()), (10, "Tea Room"));
        assert!(world.directory.describe(NAMED_GUILD, 10).is_none());
        // A member leaving a group is named, and the group's members change.
        let gone = world.on(EVENT_CHANNEL_RECIPIENT_REMOVE, r#"{"channel_id":"21","user":{"id":"41","username":"cat"}}"#);
        assert_eq!(gone[0].text, "cat");
        assert_eq!(world.directory.channel_name(21), "Bobby");
        // A deleted group is named by its members.
        let deleted = world.on(EVENT_CHANNEL_DELETE, r#"{"id":"21","type":3}"#);
        assert_eq!(deleted[0].text, "Bobby");
        // Name-only dispatches are learned and never delivered.
        assert!(world.on(LEARN_GUILD, r#"{"id":"13","name":"New Place","channels":[{"id":"14","name":"lobby"}],"members":[{"user":{"id":"50","username":"dee"}}]}"#).is_empty());
        assert_eq!((world.directory.channel_name(14).as_str(), world.directory.user_name(50).as_str()), ("lobby", "dee"));
        world.on(LEARN_CHANNEL, r#"{"id":"14","guild_id":"13","name":"hall","type":0}"#);
        assert_eq!(world.directory.describe(NAMED_CHANNEL, 14).unwrap()["guild"], "13");
        assert_eq!(world.directory.channel_name(14), "hall");
        world.on(LEARN_MEMBERS, r#"{"guild_id":"13","members":[{"user":{"id":"51","username":"eve"}}]}"#);
        assert_eq!(world.directory.user_name(51), "eve");
        // A second `READY` starts the lists again.
        world.on(EVENT_READY, r#"{"user":{"id":"7","username":"me"},"guilds":[],"relationships":[],"private_channels":[]}"#);
        assert_eq!(world.directory.list(NAMED_GUILD), Value::Array(Vec::new()));
        assert_eq!(world.directory.list(NAMED_CHANNEL), Value::Array(Vec::new()));
    }

    #[test]
    fn kinds_need_the_general_permissions() {
        assert_eq!(permission(EVENT_MESSAGE_DELETE), "messages:read");
        assert_eq!(permission(EVENT_READ_STATE), "messages:read");
        assert_eq!(permission(EVENT_TYPING_START), "account:conversations");
        assert_eq!(permission(EVENT_READY), "account:conversations");
        assert_eq!(kinds(event_bit(EVENT_MESSAGE_CREATE) | event_bit(EVENT_VOICE_STATE)).collect::<Vec<_>>(), [1, 12]);
        // Name-only dispatches are not kinds a plugin can ask for.
        assert!(EVENTS.iter().all(|&(_, kind)| kind <= EVENT_LAST || kind >= LEARN_GUILD));
    }

    /// Runs the locator and check, offline, on the installed Phoenix and on
    /// the Windows x64 build kept for offline checks. Skips what is not
    /// on this PC.
    #[test]
    fn finds_the_event_handlers_on_every_windows_build() {
        let installed = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from).or_else(|| {
            protoncord_hook::location::installed()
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

    #[test]
    fn a_lookup_asks_each_account_s_state_the_latest_first() {
        // Not client states: nothing here reads them.
        let (first, second) = (0x7ff0_0000_0000, 0x7ff0_0001_0000);
        remember_store(first);
        remember_store(second);
        remember_store(first);
        assert_eq!(stores().filter(|&store| store == first).count(), 1);
        STORE.store(second, Ordering::Release);
        let mut asked = Vec::new();
        let found = from_stores(|store| {
            asked.push(store);
            (store == first).then_some("found")
        });
        assert_eq!(found, Some("found"));
        assert_eq!(asked, [second, first]);
        // The latest is asked once, and an answer from it ends the search.
        asked.clear();
        assert_eq!(from_stores(|store| { asked.push(store); Some(store) }), Some(second));
        assert_eq!(asked, [second]);
    }
}
