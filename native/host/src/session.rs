//! The signed-in Discord sessions, borrowed from Phoenix's own REST clients
//! so the host can make the few API calls plugins are allowed: DM metadata,
//! history pages, ciphertext posts and encrypted uploads.
//!
//! Phoenix keeps every signed-in account connected, and each has its own
//! REST client making requests at any time. The host keeps one session per
//! account and tells which one Phoenix's window shows by the client the
//! message rows on screen are drawn with (see `drawn`), and until it knows
//! whose that is, by what the window itself asks for (see `note`). Two
//! accounts can be in one conversation, and switching between them there
//! asks Discord for nothing: only the rows tell.
//!
//! The token is found by content, never by offset: a string within a few
//! pointers of the request builder's client argument, shaped like a user
//! token whose first segment decodes to the account's user ID. The account
//! ID therefore comes from the token itself. The token stays in this
//! process's memory, is erased when replaced, is never logged, and is sent
//! only to discord.com over TLS.

use crate::net;
use protoncord_hook::memory;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{
        LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

/// How many pointers deep from the client argument strings are looked for.
const DEPTH: u32 = 6;
const WINDOW: usize = 0x400;
/// Most blocks read in one search, so an odd pointer graph stays cheap.
const MAX_BLOCKS: usize = 20_000;
/// A failed search is not repeated for the same client sooner than this.
const RETRY: Duration = Duration::from_secs(30);
/// The most signed-in accounts whose sessions are kept.
const MOST_SESSIONS: usize = 8;
/// The most channels whose account is remembered.
const MOST_CHANNELS: usize = 4096;
/// How long a window's rows must have been one client's before what is typed
/// there says whose client it is: what was typed just before another account
/// was switched to may be sent after it.
const SETTLED: Duration = Duration::from_secs(1);
const API: &str = "/api/v9";
/// Discord's own default when the client's user agent is not found.
const FALLBACK_AGENT: &str = "Discord-Native";

/// How long a conversation's member list is believed: Discord says at once
/// when it changes, unless Phoenix is not connected just then.
const ROSTER_LIFE: Duration = Duration::from_secs(5 * 60);
/// The most conversations whose member list is kept.
const MOST_ROSTERS: usize = 32;

/// DM and group DM: the only conversations plugins may reach.
pub(crate) const DM: u64 = 1;
pub(crate) const GROUP_DM: u64 = 3;

struct Session {
    /// The account's REST client, as `shared` tells it.
    client: usize,
    /// Where the token's `(pointer, length)` pair was found, and the offset
    /// of its bytes from that pointer.
    slot: usize,
    delta: usize,
    account: u64,
    token: Zeroizing<String>,
    agent: Option<String>,
    properties: Option<String>,
}

#[derive(Default)]
struct Store {
    /// One session for each signed-in account Phoenix has made a request
    /// for, oldest first.
    sessions: Vec<Session>,
    /// Clients whose search found no session, and when.
    failed: HashMap<usize, Instant>,
    /// A search is running on its own thread.
    scanning: bool,
    /// The account Phoenix's window shows, as `note` last learned it.
    focused: Option<u64>,
    /// The client the chat pane's rows were last drawn with.
    window: Option<Window>,
    /// The channels Discord said an account cannot see.
    refused: HashSet<(u64, u64)>,
    /// The account of each client rows were drawn with, once known. None
    /// for one that was said to be two accounts': it tells nothing.
    owners: HashMap<usize, Option<u64>>,
    /// Clients whose account was looked for in what they hold.
    traced: HashSet<usize>,
    /// A client is being looked through on its own thread.
    tracing: bool,
    /// The account the rows were last told Phoenix's window shows.
    viewer: Option<u64>,
    /// The accounts whose sessions the log has reported.
    announced: HashSet<u64>,
    /// Channel kinds never change, so each is fetched once.
    kinds: HashMap<u64, u64>,
    /// The account whose client last made a request about each channel.
    channels: HashMap<u64, u64>,
}

/// The client of the signed-in account whose window draws rows, by the
/// address of its `ArcInner`: an identity, looked through only for which
/// REST client it holds.
#[derive(Clone, Copy)]
struct Window {
    client: usize,
    /// The conversation whose rows it drew last.
    channel: u64,
    /// Since when every row has been drawn with this client.
    since: Instant,
}

impl Store {
    /// The session of the account Phoenix's window shows.
    fn shown(&self) -> Option<&Session> {
        self.viewing(crate::chat::shown())
    }

    /// The session of the account whose window shows `channel` in its chat
    /// pane: the one whose rows these are, else the one that last reached
    /// that conversation, else the one `note` last saw the window ask for,
    /// else the one found last. Never one Discord said cannot see it, while
    /// there is another.
    fn viewing(&self, channel: Option<u64>) -> Option<&Session> {
        let sees = |account: &u64| channel.is_none_or(|channel| self.sees(*account, channel));
        channel
            .and_then(|channel| {
                self.drawn_for(channel).filter(sees).or_else(|| self.channels.get(&channel).copied().filter(sees))
            })
            .or(self.focused.filter(sees))
            .and_then(|account| self.of_account(account))
            .or_else(|| self.sessions.iter().rev().find(|session| sees(&session.account)))
            .or_else(|| self.sessions.last())
    }

    /// Whether Discord did not say that `account` cannot see `channel`.
    fn sees(&self, account: u64, channel: u64) -> bool {
        !self.refused.contains(&(channel, account))
    }

    /// The account the rows of `channel` were last drawn for, if the last
    /// rows drawn were `channel`'s and their client is known.
    fn drawn_for(&self, channel: u64) -> Option<u64> {
        let window = self.window.filter(|window| window.channel == channel)?;
        self.owners.get(&window.client).copied().flatten()
    }

    fn of_account(&self, account: u64) -> Option<&Session> {
        self.sessions.iter().find(|session| session.account == account)
    }

    /// The session of the account Phoenix's window shows if `channel` is the
    /// conversation in its chat pane, else of the one Phoenix's own requests
    /// about it were last made for, else the one the window shows.
    fn of_channel(&self, channel: u64) -> Option<&Session> {
        let shown = crate::chat::shown();
        if shown == Some(channel) {
            return self.viewing(shown);
        }
        self.channels
            .get(&channel)
            .filter(|&&account| self.sees(account, channel))
            .and_then(|&account| self.of_account(account))
            .or_else(|| self.shown().filter(|session| self.sees(session.account, channel)))
            .or_else(|| self.viewing(Some(channel)))
    }

    /// Keeps `session` as its account's, in place of any earlier one of
    /// that account or that client.
    fn keep(&mut self, session: Session) {
        let (account, client) = (session.account, session.client);
        let known = self.sessions.iter().any(|old| old.account == account && old.token == session.token);
        let moved = self.sessions.iter().any(|old| old.client == client && old.account != account);
        self.sessions.retain(|old| old.account != account && old.client != client);
        if self.sessions.len() >= MOST_SESSIONS {
            self.sessions.remove(0);
        }
        self.sessions.push(session);
        self.failed.remove(&client);
        if self.focused.is_none() {
            self.focused = Some(account);
        }
        if !known || moved {
            // A client made since may be where one signed out was.
            self.owners.clear();
            self.traced.clear();
            self.refused.clear();
        }
        self.count();
    }

    /// Discord said that `account` cannot see `channel`: whatever named it
    /// as the one to ask as was wrong.
    fn refuse(&mut self, account: u64, channel: u64) {
        if self.refused.len() >= MOST_CHANNELS {
            self.refused.clear();
        }
        self.refused.insert((channel, account));
        if self.drawn_for(channel) == Some(account)
            && let Some(window) = self.window
        {
            self.owners.insert(window.client, None);
        }
        if self.channels.get(&channel) == Some(&account) {
            self.channels.remove(&channel);
        }
        if crate::chat::shown() == Some(channel) {
            self.focused = self.viewing(Some(channel)).map(|session| session.account);
        }
    }

    fn count(&self) {
        SEVERAL.store(self.sessions.len() > 1, Ordering::Release);
    }

    /// Rows of `channel`, the conversation in the chat pane, are drawn with
    /// the client at `client`.
    fn drew(&mut self, client: usize, channel: u64, now: Instant) {
        let since = self.window.filter(|window| window.client == client).map_or(now, |window| window.since);
        self.window = Some(Window { client, channel, since });
        self.focus_window();
    }

    /// The window shows the account its last rows were drawn for, if known,
    /// in whatever conversation it goes on to show.
    fn focus_window(&mut self) {
        if let Some(account) = self.window.and_then(|window| self.drawn_for(window.channel)) {
            self.focused = Some(account);
        }
    }

    /// `account` made a request about each of `routes`, while the chat pane
    /// shows `shown`.
    fn asked(&mut self, account: u64, routes: &[(u64, bool)], shown: Option<u64>, now: Instant) {
        if self.channels.len() >= MOST_CHANNELS {
            self.channels.clear();
        }
        for &(channel, _) in routes {
            self.channels.insert(channel, account);
            self.refused.remove(&(channel, account));
        }
        if let Some(&(channel, _)) = routes.iter().find(|(_, typing)| *typing) {
            self.typed(account, channel, now);
            self.focused = Some(account);
        } else if let Some(channel) = shown.filter(|shown| routes.iter().any(|(channel, _)| channel == shown))
            && self.drawn_for(channel).is_none_or(|drawn| drawn == account)
        {
            self.focused = Some(account);
        }
    }

    /// Learns whose the window's client is from what is typed in the
    /// conversation it draws, once rows were drawn with two clients: only
    /// then do they tell accounts apart. One said to be another account's
    /// before tells nothing any more.
    fn typed(&mut self, account: u64, channel: u64, now: Instant) {
        let settled = |window: &Window| {
            window.channel == channel && now.saturating_duration_since(window.since) >= SETTLED
        };
        let Some(window) = self.window.filter(settled) else { return };
        match self.owners.get_mut(&window.client) {
            Some(owner) if *owner != Some(account) => *owner = None,
            Some(_) => {}
            None if self.traced.len() > 1 => {
                self.owners.insert(window.client, Some(account));
            }
            None => {}
        }
    }

    /// The window's client, if its account is not known and was not looked
    /// for yet, and the sessions it may be one of.
    fn next_trace(&mut self) -> Option<(usize, Vec<(usize, u64)>)> {
        if self.tracing || self.sessions.len() < 2 {
            return None;
        }
        let client = self.window?.client;
        if self.owners.contains_key(&client) || !self.traced.insert(client) {
            return None;
        }
        self.tracing = true;
        Some((client, self.sessions.iter().map(|session| (session.client, session.account)).collect()))
    }

    /// The account Phoenix's window shows, if the rows were last told
    /// another. Nothing to tell while only one was ever signed in.
    fn changed(&mut self) -> Option<u64> {
        if self.viewer.is_none() && self.sessions.len() < 2 {
            return None;
        }
        let account = self.shown()?.account;
        (self.viewer.replace(account) != Some(account)).then_some(account)
    }
}

/// Whether more than one account is signed in.
static SEVERAL: AtomicBool = AtomicBool::new(false);
/// What `drawn` was last given, so that the same again costs nothing.
static DRAWN: (AtomicUsize, AtomicU64) = (AtomicUsize::new(0), AtomicU64::new(0));

/// Called on Phoenix's UI thread for each row drawn in the conversation the
/// chat pane shows, while several accounts are signed in: `client` is the
/// `ArcInner` of the client the row is drawn with, which every account has
/// its own of. A switch of accounts is seen here before the first row of the
/// other account is drawn.
pub(crate) fn drawn(client: usize, channel: u64) {
    if DRAWN.0.load(Ordering::Relaxed) == client && DRAWN.1.load(Ordering::Relaxed) == channel {
        return;
    }
    if !plausible(client) {
        return;
    }
    DRAWN.0.store(client, Ordering::Relaxed);
    DRAWN.1.store(channel, Ordering::Relaxed);
    let mut store = store();
    store.drew(client, channel, Instant::now());
    trace(&mut store);
    settle(store);
}

/// Looks for whose the window's client is, on a thread of its own.
fn trace(store: &mut Store) {
    let Some((client, sessions)) = store.next_trace() else { return };
    let spawned = std::thread::Builder::new()
        .name("protoncord-account".into())
        .spawn(move || {
            let found = holder(client, &sessions);
            let mut store = self::store();
            store.tracing = false;
            let still = |account: &u64| {
                store.sessions.iter().any(|session| sessions.contains(&(session.client, *account)))
            };
            match found.filter(still) {
                Some(account) => {
                    store.owners.entry(client).or_insert(Some(account));
                    if crate::chat::shown() == store.window.map(|window| window.channel) {
                        store.focus_window();
                    }
                    crate::log("session", "INFO", &format!("Phoenix's window for account {account} is known by its client"));
                }
                None => crate::log(
                    "session",
                    "WARN",
                    "Phoenix's window does not say whose it is; what it asks Discord for does",
                ),
            }
            // The window may be another account's by now.
            trace(&mut store);
            settle(store);
        });
    if spawned.is_err() {
        store.tracing = false;
    }
}

/// Tells the rows if Phoenix's window now shows another account than they
/// were last told.
fn settle(mut store: MutexGuard<'static, Store>) {
    let Some(account) = store.changed() else { return };
    drop(store);
    crate::log("session", "INFO", &format!("Phoenix shows account {account}"));
    crate::projection::account_shown(account);
}

/// The account among `clients`, REST clients and their accounts, whose REST
/// client is the fewest pointers away from the client whose `ArcInner` is at
/// `arc`. None if there is none near. Nothing is read but which addresses it
/// holds.
///
/// How large the client is is not known, so what is read of it may run on
/// into the next one's, which is laid out alike: of two as many pointers
/// away, the one reached from nearer its start is its own. None if both are
/// reached from the same place, such as a list of every client.
fn holder(arc: usize, clients: &[(usize, u64)]) -> Option<u64> {
    /// The client itself is larger than what it points at.
    const ROOT: usize = 0x2000;
    const STEPS: usize = 3;
    let named = |word: usize| clients.iter().find(|&&(client, _)| holds(word, client)).map(|&(_, account)| account);
    let mut seen = HashSet::from([arc]);
    // Each block, and where in the client the way to it starts.
    let mut level = vec![(arc, None)];
    let mut blocks = 0;
    for step in 0..=STEPS {
        let (mut found, mut next) = (BTreeSet::new(), Vec::new());
        for (address, start) in std::mem::take(&mut level) {
            blocks += 1;
            if blocks > MAX_BLOCKS {
                return None;
            }
            let size = if step == 0 { ROOT } else { WINDOW };
            let parts = (0..size).step_by(WINDOW).map_while(|offset| Some((offset, block(address + offset)?)));
            for (offset, part) in parts {
                for (index, word) in part.chunks_exact(8).enumerate() {
                    let word = usize::from_le_bytes(word.try_into().unwrap());
                    if !plausible(word) {
                        continue;
                    }
                    let start = start.unwrap_or(offset + index * 8);
                    if let Some(account) = named(word) {
                        found.insert((start, account));
                    } else if seen.insert(word) {
                        next.push((word, Some(start)));
                    }
                }
            }
        }
        if let Some((nearest, account)) = found.pop_first() {
            return found.first().is_none_or(|&(start, _)| start != nearest).then_some(account);
        }
        level = next;
    }
    None
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(Mutex::default);

fn store() -> MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The REST client behind the builder's client argument, by which accounts
/// are told apart. The argument is where a handle is, whose first word is an
/// `Arc` of the client: every request may bring a handle of its own, as each
/// upload does, and what was one's address is another's later. The argument
/// itself where it is no such handle.
fn shared(handle: usize) -> usize {
    let counted = |client: &usize| {
        let count = |at: usize| memory::read_usize(at).is_some_and(|count| (1..1 << 32).contains(&count));
        plausible(*client) && count(*client) && count(*client + 8)
    };
    memory::read_usize(handle).filter(counted).unwrap_or(handle)
}

/// Whether `word` points at `client`: at its counts, as an `Arc` does, or
/// at what comes after them, as a reference does.
fn holds(word: usize, client: usize) -> bool {
    word == client || word == client + 16
}

/// Called with the REST builder's client argument, where the client's
/// handle is, on every Discord request. Cheap when nothing
/// changed: one re-read of the client's remembered token. Searching runs on
/// its own thread, since heavy work on Phoenix's request threads
/// destabilizes it.
pub(crate) fn observe(handle: usize) {
    if !plausible(handle) {
        return;
    }
    let client = shared(handle);
    let mut guard = store();
    if let Some(index) = guard.sessions.iter().position(|session| session.client == client) {
        if still_there(&guard.sessions[index]) {
            announce(&mut guard);
            return;
        }
        // Signed out, or signed in again with a new token.
        guard.sessions.remove(index);
        guard.count();
    }
    if guard.scanning || guard.failed.get(&client).is_some_and(|at| at.elapsed() < RETRY) {
        return;
    }
    guard.scanning = true;
    drop(guard);
    let spawned = std::thread::Builder::new()
        .name("protoncord-session".into())
        .spawn(move || {
            let found = find(client);
            let mut store = store();
            store.scanning = false;
            match found {
                Some(session) => store.keep(session),
                None => {
                    store.failed.retain(|_, at| at.elapsed() < RETRY);
                    store.failed.insert(client, Instant::now());
                }
            }
            announce(&mut store);
            trace(&mut store);
            settle(store);
        });
    if spawned.is_err() {
        store().scanning = false;
    }
}

/// Whether more than one account is signed in, so that which one Phoenix's
/// window shows matters.
pub(crate) fn several() -> bool {
    SEVERAL.load(Ordering::Acquire)
}

/// Notes the routes of a request made with the client of `handle`: each
/// channel it is about is one that client's account reaches. Only Phoenix's window sends typing
/// indicators, and it asks about the conversation its chat pane shows: the
/// account such a request is made for is the one the window shows, unless
/// the rows there are known to be another's.
pub(crate) fn note(handle: usize, paths: &[String]) {
    let routes: Vec<(u64, bool)> = paths.iter().filter_map(|path| channel_route(path)).collect();
    if routes.is_empty() {
        return;
    }
    let client = shared(handle);
    let mut store = store();
    let Some(account) = store.sessions.iter().find(|session| session.client == client).map(|session| session.account)
    else {
        return;
    };
    store.asked(account, &routes, crate::chat::shown(), Instant::now());
    settle(store);
}

/// The channel a request for `path` is about, and whether it is a typing
/// indicator, which only Phoenix's window sends.
fn channel_route(path: &str) -> Option<(u64, bool)> {
    let path = path.split('?').next().unwrap_or(path);
    let mut parts = path.trim_start_matches('/').split('/');
    if parts.next() != Some("channels") {
        return None;
    }
    let channel = parts.next()?.parse::<u64>().ok()?;
    let typing = parts.next() == Some("typing") && parts.next().is_none();
    Some((channel, typing))
}

/// Reports each new session once the log is open: Phoenix's first
/// requests come before it.
fn announce(store: &mut Store) {
    if !crate::log_open() {
        return;
    }
    let new: Vec<u64> = store
        .sessions
        .iter()
        .map(|session| session.account)
        .filter(|account| !store.announced.contains(account))
        .collect();
    for account in new {
        crate::log("session", "INFO", &format!("Discord session ready for account {account}"));
        store.announced.insert(account);
    }
}

fn still_there(session: &Session) -> bool {
    let (Some(pointer), Some(length)) = (
        memory::read_usize(session.slot),
        memory::read_usize(session.slot + 8),
    ) else {
        return false;
    };
    length == session.token.len()
        && memory::read(pointer + session.delta, length)
            .map(Zeroizing::new)
            .is_some_and(|bytes| bytes.as_slice() == session.token.as_bytes())
}

/// The account Phoenix's window shows, once Phoenix has made a request.
pub(crate) fn account() -> Option<u64> {
    store().shown().map(|session| session.account)
}

/// What a plugin's call that needs a session answers without one:
/// `PC_INVALID_STATE` until Phoenix makes its first signed-in request, or
/// `PC_UNSUPPORTED` on a build whose send guard, where sessions are
/// recognised, was not installed, since then none ever comes.
pub(crate) fn absent() -> protoncord_phoenix_api::Status {
    if crate::startup::site_status(crate::startup::SiteKind::SendGuard).is_err() {
        protoncord_phoenix_api::UNSUPPORTED
    } else {
        protoncord_phoenix_api::INVALID_STATE
    }
}

/// The account a request about `channel` is made as: the one Phoenix's
/// window shows if it shows `channel`, else the one Phoenix's own requests
/// about it were last made for.
pub(crate) fn account_for(channel: u64) -> Option<u64> {
    store().of_channel(channel).map(|session| session.account)
}

/// The account a request being made for the REST executor's `future` is
/// made for: the only signed-in account whose client the future holds.
/// None when that cannot be told.
pub(crate) fn account_in(future: usize) -> Option<u64> {
    const WINDOW: usize = 0x400;
    if !plausible(future) {
        return None;
    }
    let clients: Vec<(usize, u64)> =
        store().sessions.iter().map(|session| (session.client, session.account)).collect();
    let words = memory::read(future, WINDOW)?;
    let mut found = None;
    for word in words.chunks_exact(8).map(|word| usize::from_le_bytes(word.try_into().unwrap())) {
        // It keeps where the handle is, or a handle.
        let held = |client| holds(word, client) || (plausible(word) && memory::read_usize(word) == Some(client));
        if let Some(&(_, account)) = clients.iter().find(|&&(client, _)| held(client)) {
            if found.is_some_and(|other| other != account) {
                return None;
            }
            found = Some(account);
        }
    }
    found
}

fn find(client: usize) -> Option<Session> {
    let found = search(client);
    let Some((slot, delta, account, token)) = found.token else {
        // Counts only: nothing read is ever logged.
        crate::log(
            "session",
            "WARN",
            &format!(
                "no Discord session in Phoenix's REST client yet ({} blocks, {} unreadable, {} token-shaped strings)",
                found.blocks, found.unreadable, found.shaped
            ),
        );
        return None;
    };
    Some(Session {
        client,
        slot,
        delta,
        account,
        token,
        agent: found.agent,
        properties: found.properties,
    })
}

#[derive(Default)]
struct Found {
    token: Option<(usize, usize, u64, Zeroizing<String>)>,
    agent: Option<String>,
    properties: Option<String>,
    blocks: usize,
    unreadable: usize,
    shaped: usize,
}

fn plausible(pointer: usize) -> bool {
    pointer > 0x10000 && pointer >> 47 == 0 && pointer.is_multiple_of(8)
}

/// Up to `WINDOW` bytes at `address`, stopping at the page end when the
/// next page is not readable.
fn block(address: usize) -> Option<Vec<u8>> {
    memory::read(address, WINDOW).or_else(|| {
        let to_page_end = (0x1000 - (address & 0xfff)).min(WINDOW);
        (to_page_end >= 16).then(|| memory::read(address, to_page_end)).flatten()
    })
}

/// Breadth first, so the nearest fields are read before the block budget
/// is spent on deep, unrelated pointers.
fn search(client: usize) -> Found {
    let mut found = Found::default();
    let mut seen = std::collections::HashSet::new();
    let mut queue = std::collections::VecDeque::from([(client, 0)]);
    while let Some((address, depth)) = queue.pop_front() {
        if found.token.is_some() && found.agent.is_some() && found.properties.is_some()
            || found.blocks >= MAX_BLOCKS
        {
            break;
        }
        if !seen.insert(address) {
            continue;
        }
        found.blocks += 1;
        let Some(block) = block(address) else {
            found.unreadable += 1;
            continue;
        };
        let word = |i: usize| usize::from_le_bytes(block[i..i + 8].try_into().unwrap());
        for offset in (0..block.len() - 15).step_by(8) {
            let (pointer, length) = (word(offset), word(offset + 8));
            if pointer < 0x10000 || pointer >> 47 != 0 {
                continue;
            }
            if (20..=4096).contains(&length) {
                // A `String`/`Vec`/`Bytes` points at its text; an `Arc<str>`
                // points 16 bytes before it.
                for delta in [0, 16] {
                    let Some(bytes) = memory::read(pointer + delta, length).map(Zeroizing::new)
                    else {
                        continue;
                    };
                    if token_shaped(&bytes) {
                        found.shaped += 1;
                    }
                    if found.token.is_none()
                        && let Some(account) = token_account(&bytes)
                    {
                        let token = Zeroizing::new(String::from_utf8(bytes.to_vec()).unwrap());
                        found.token = Some((address + offset, delta, account, token));
                    } else if found.agent.is_none() && bytes.starts_with(b"Mozilla/5.0 ") {
                        found.agent = header_value(&bytes);
                    } else if found.properties.is_none() && bytes.starts_with(b"eyJvcyI6") {
                        found.properties = header_value(&bytes);
                    }
                }
            }
            if depth < DEPTH && plausible(pointer) {
                queue.push_back((pointer, depth + 1));
            }
        }
    }
    found
}

/// Three dot-separated base64 segments, like a token of any kind.
fn token_shaped(bytes: &[u8]) -> bool {
    (40..=300).contains(&bytes.len())
        && bytes.iter().filter(|&&b| b == b'.').count() == 2
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b"-_.+/".contains(&b))
}

fn header_value(bytes: &[u8]) -> Option<String> {
    (bytes.len() <= 2048 && bytes.iter().all(|&b| (0x20..0x7f).contains(&b)))
        .then(|| String::from_utf8(bytes.to_vec()).ok())
        .flatten()
}

/// The user ID a Discord user token belongs to: `<base64 ID>.<time>.<mac>`.
fn token_account(bytes: &[u8]) -> Option<u64> {
    if !(50..=200).contains(&bytes.len())
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b"-_.+/".contains(&b))
    {
        return None;
    }
    let mut parts = bytes.split(|&b| b == b'.');
    let (id, time, mac) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || time.len() < 4 || mac.len() < 20 {
        return None;
    }
    let digits = base64(id)?;
    (15..=20).contains(&digits.len())
        .then_some(())
        .filter(|()| digits.iter().all(u8::is_ascii_digit))?;
    std::str::from_utf8(&digits)
        .ok()?
        .parse()
        .ok()
        .filter(|&id| id != 0)
}

/// Unpadded base64 in either alphabet.
fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let value = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let (mut bits, mut count, mut out) = (0u32, 0, Vec::new());
    for &b in text {
        bits = bits << 6 | u32::from(value(b)?);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

/// A Discord API call: one about a channel as the account that reaches it
/// (see `account_for`), any other as the account Phoenix's window shows.
/// It is sent in its turn and waits out rate limits (see [`crate::pace`]);
/// the response body is returned for any status.
pub(crate) fn api(method: &str, path: &str, body: Option<&str>) -> Result<(u32, Vec<u8>), String> {
    api_as(None, method, path, body)
}

/// A Discord API call as `account`, which must be signed in, or as the one
/// `api` makes it as: if that one turns out not to see the channel, as the
/// one that does, where nothing is said in anyone's name.
fn api_as(account: Option<u64>, method: &str, path: &str, body: Option<&str>) -> Result<(u32, Vec<u8>), String> {
    let (asked, status, answer) = call(account, method, path, body)?;
    let Some((channel, _)) = channel_route(path).filter(|_| status == FORBIDDEN && several()) else {
        return Ok((status, answer));
    };
    let about = format!("/channels/{channel}");
    // Discord also forbids what an account may not do in a channel it sees.
    let unseen = (method == "GET" && path == about)
        || call(Some(asked), "GET", &about, None).is_ok_and(|(_, status, _)| status == FORBIDDEN);
    if !unseen {
        return Ok((status, answer));
    }
    let next = {
        let mut store = store();
        store.refuse(asked, channel);
        let next = store.of_channel(channel).map(|session| session.account);
        settle(store);
        next
    };
    crate::log("session", "WARN", &format!("account {asked} cannot see channel {channel}"));
    // What is written was written for the account it was first sent as.
    let anyones = method == "GET" || path == format!("{about}/attachments");
    match next.filter(|&next| account.is_none() && anyones && next != asked) {
        // Nothing came of the refused call.
        Some(next) => call(Some(next), method, path, body).map(|(_, status, answer)| (status, answer)),
        None => Ok((status, answer)),
    }
}

/// Discord's answer to who may not.
const FORBIDDEN: u32 = 403;

/// One Discord API call, as `api_as` first makes it: the account it was made
/// as, the answer's status and its body.
fn call(account: Option<u64>, method: &str, path: &str, body: Option<&str>) -> Result<(u64, u32, Vec<u8>), String> {
    let (account, headers) = {
        let store = store();
        let session = match (account, channel_route(path)) {
            (Some(account), _) => store.of_account(account),
            (None, Some((channel, _))) => store.of_channel(channel),
            (None, None) => store.shown(),
        }
        .ok_or(crate::send::SESSION_UNAVAILABLE)?;
        let mut headers = vec![(
            "Authorization".to_owned(),
            Zeroizing::new(session.token.as_str().to_owned()),
        )];
        if body.is_some() {
            headers.push(("Content-Type".into(), Zeroizing::new("application/json".into())));
        }
        if let Some(properties) = &session.properties {
            headers.push(("X-Super-Properties".into(), Zeroizing::new(properties.clone())));
        }
        let agent = session.agent.clone().unwrap_or_else(|| FALLBACK_AGENT.into());
        headers.push(("User-Agent".into(), Zeroizing::new(agent)));
        (session.account, headers)
    };
    crate::pace::send(account, method, path, || {
        net::discord_api(method, &format!("{API}{path}"), body.map(str::as_bytes), &headers)
    })
    .map(|(status, answer)| (account, status, answer))
}

/// `answer` without any signed-in account's token, should Discord have
/// written one there: an answer handed to a plugin never holds one.
pub(crate) fn without_token(mut answer: Vec<u8>) -> Vec<u8> {
    for session in &store().sessions {
        strike(&mut answer, session.token.as_bytes());
    }
    answer
}

/// Writes `[removed]` over every `secret` in `text`.
fn strike(text: &mut Vec<u8>, secret: &[u8]) {
    if secret.is_empty() {
        return;
    }
    let mut from = 0;
    while let Some(at) = text[from..].windows(secret.len()).position(|window| window == secret) {
        text.splice(from + at..from + at + secret.len(), *b"[removed]");
        from += at + b"[removed]".len();
    }
}

/// A successful JSON API call.
pub(crate) fn json(method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>, String> {
    json_as(None, method, path, body)
}

/// A successful JSON API call as `account`, or as the one `api` picks.
pub(crate) fn json_as(account: Option<u64>, method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>, String> {
    let (status, response) = api_as(account, method, path, body)?;
    if (200..300).contains(&status) {
        Ok(response)
    } else {
        Err(format!("Discord answered {method} with HTTP {status}"))
    }
}

/// A DM or group DM's channel object as `account` sees it, or as the one
/// `api` picks does, and its kind. The members Discord lists in it are the
/// others: whoever asks is not one.
pub(crate) fn dm_channel(account: Option<u64>, channel: u64) -> Result<(u64, Value), String> {
    let mut asker = account.or_else(|| account_for(channel));
    let changes = rosters().changes;
    let ask = |asker| json_as(asker, "GET", &format!("/channels/{channel}"), None);
    let mut answer = ask(asker);
    if answer.is_err() && account.is_none() {
        // The one picked may have turned out not to see it.
        let next = account_for(channel);
        if next != asker {
            asker = next;
            answer = ask(asker);
        }
    }
    let body = answer?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| "invalid channel JSON")?;
    let kind = value["type"].as_u64().ok_or("channel has no type")?;
    store().kinds.insert(channel, kind);
    if kind != DM && kind != GROUP_DM {
        return Err("not a DM or group DM".into());
    }
    if let Some(asker) = asker
        && crate::events::watches_members()
    {
        rosters().keep((asker, channel), (kind, listed(&value)), changes, Instant::now());
    }
    Ok((kind, value))
}

/// The members Discord lists in a channel object.
fn listed(channel: &Value) -> Vec<u64> {
    channel["recipients"].as_array().into_iter().flatten().filter_map(|user| user["id"].as_str()?.parse().ok()).collect()
}

/// A conversation's kind and members, as Discord listed them to an account.
type Roster = (u64, Vec<u64>);

/// The member lists Discord gave lately: a message to a group is sealed for
/// its members, and asking who they are each time would keep it waiting.
#[derive(Default)]
struct Rosters {
    known: HashMap<(u64, u64), (Instant, Roster)>,
    /// How often any conversation changed: a list asked for before a change
    /// and answered after it may lack it, and is not kept.
    changes: u64,
}

static ROSTERS: LazyLock<Mutex<Rosters>> = LazyLock::new(Default::default);
/// Held while a member list is asked for, so whoever needs it meanwhile
/// waits for that answer rather than asking again.
static ASKING: Mutex<()> = Mutex::new(());

fn rosters() -> MutexGuard<'static, Rosters> {
    ROSTERS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Rosters {
    fn get(&self, key: (u64, u64), now: Instant) -> Option<&Roster> {
        let (at, roster) = self.known.get(&key)?;
        (now.saturating_duration_since(*at) < ROSTER_LIFE).then_some(roster)
    }

    fn keep(&mut self, key: (u64, u64), roster: Roster, changes: u64, now: Instant) {
        if changes != self.changes {
            return;
        }
        if self.known.len() >= MOST_ROSTERS && !self.known.contains_key(&key) {
            let oldest = self.known.iter().min_by_key(|(_, (at, _))| *at).map(|(key, _)| *key);
            oldest.map(|oldest| self.known.remove(&oldest));
        }
        self.known.insert(key, (now, roster));
    }

    /// Forgets the conversations whose ID is anywhere in `event`.
    fn changed(&mut self, event: &[u8]) {
        self.changes += 1;
        self.known.retain(|(_, channel), _| memchr::memmem::find(event, channel.to_string().as_bytes()).is_none());
    }
}

/// Called with the gateway's event for a conversation that was made, was
/// changed, gained or lost a member or is gone, before Phoenix applies it.
pub(crate) fn members_changed(event: &[u8]) {
    rosters().changed(event);
}

/// The kind of a DM or group DM and its members as `account` sees them, or
/// as the one `api` picks does: from Discord's last answer where nothing
/// changed since.
pub(crate) fn members(account: Option<u64>, channel: u64) -> Result<(u64, Vec<u64>), String> {
    let Some(asker) = account.or_else(|| account_for(channel)) else {
        return Err(crate::send::SESSION_UNAVAILABLE.into());
    };
    // An account that signed out is asked for nothing, and told nothing.
    let known = || rosters().get((asker, channel), Instant::now()).cloned().filter(|_| store().of_account(asker).is_some());
    if let Some(roster) = known() {
        return Ok(roster);
    }
    let _asking = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(roster) = known() {
        return Ok(roster);
    }
    dm_channel(account, channel).map(|(kind, value)| (kind, listed(&value)))
}

/// Called with the routes of a request made with `handle`'s client. Where it says that the
/// user types in a group that is protected, the group's members are asked
/// for now, so the message does not wait for them.
pub(crate) fn expect_message(handle: usize, paths: &[String]) {
    let Some((channel, _)) = paths.iter().filter_map(|path| channel_route(path)).find(|(_, typing)| *typing) else {
        return;
    };
    let account = {
        let store = store();
        if store.kinds.get(&channel) == Some(&DM) {
            return;
        }
        let client = shared(handle);
        store.sessions.iter().find(|session| session.client == client).map(|session| session.account)
    };
    let Some(account) = account else { return };
    if crate::policy::try_is_protected(account, channel) != Some(true)
        || rosters().get((account, channel), Instant::now()).is_some()
    {
        return;
    }
    let _ = std::thread::Builder::new().name("protoncord-roster".into()).spawn(move || {
        let _ = members(Some(account), channel);
    });
}

/// Whether `channel` is a DM or group DM, from the cache when known, else
/// asked as `account` or the one `api` picks.
pub(crate) fn is_dm(account: Option<u64>, channel: u64) -> Result<bool, String> {
    if let Some(&kind) = store().kinds.get(&channel) {
        return Ok(kind == DM || kind == GROUP_DM);
    }
    match dm_channel(account, channel) {
        Ok(_) => Ok(true),
        Err(_) if store().kinds.contains_key(&channel) => Ok(false),
        Err(error) => Err(error),
    }
}

/// A client nonce in Discord's snowflake shape.
pub(crate) fn nonce() -> u64 {
    const DISCORD_EPOCH: u64 = 1_420_070_400_000;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    now.saturating_sub(DISCORD_EPOCH) << 22 | u64::from(std::process::id() & 0x3f_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_struck_from_an_answer_wherever_it_is() {
        let mut answer = br#"{"token":"abc.def","other":"xabc.defx","id":"1"}"#.to_vec();
        strike(&mut answer, b"abc.def");
        assert_eq!(answer, br#"{"token":"[removed]","other":"x[removed]x","id":"1"}"#);
        let mut none = b"nothing here".to_vec();
        strike(&mut none, b"abc.def");
        strike(&mut none, b"");
        assert_eq!(none, b"nothing here");
    }

    fn encode(text: &str) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in text.as_bytes().chunks(3) {
            let n = chunk.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn recognises_user_tokens_by_their_account() {
        let token = format!("{}.GbCdEf.{}", encode("123456789012345678"), "x".repeat(38));
        assert_eq!(token_account(token.as_bytes()), Some(123456789012345678));
        let jwt = format!("{}.{}.{}", encode("{\"alg\":\"HS256\"}"), "abcd", "y".repeat(40));
        assert_eq!(token_account(jwt.as_bytes()), None);
        assert_eq!(token_account(b"Mozilla/5.0 (Windows NT 10.0; Win64; x64) Discord"), None);
        let short = format!("{}.GbCdEf.short", encode("123456789012345678"));
        assert_eq!(token_account(short.as_bytes()), None);
    }

    #[test]
    fn a_member_list_is_kept_until_its_conversation_changes() {
        let (mut rosters, start) = (Rosters::default(), Instant::now());
        let (mine, theirs, other) = ((7, 991), (8, 991), (7, 992));
        for key in [mine, theirs, other] {
            rosters.keep(key, (GROUP_DM, vec![1, 2]), 0, start);
        }
        assert_eq!(rosters.get(mine, start), Some(&(GROUP_DM, vec![1, 2])));
        assert_eq!(rosters.get(mine, start + ROSTER_LIFE), None, "believed only so long");
        assert_eq!(rosters.get((9, 991), start), None, "each account is told its own");
        // Someone joined one of them: every account's list of it goes.
        rosters.changed(br#"{"user":{"id":"3"},"channel_id":"991"}"#);
        assert!(rosters.get(mine, start).is_none() && rosters.get(theirs, start).is_none());
        assert!(rosters.get(other, start).is_some());
        // An answer asked for before that is not kept.
        rosters.keep(mine, (GROUP_DM, vec![1, 2]), 0, start);
        assert!(rosters.get(mine, start).is_none());
        rosters.keep(mine, (GROUP_DM, vec![1, 2, 3]), 1, start);
        assert_eq!(rosters.get(mine, start), Some(&(GROUP_DM, vec![1, 2, 3])));
        for channel in 0..MOST_ROSTERS as u64 {
            rosters.keep((7, 1000 + channel), (DM, vec![1]), 1, start + Duration::from_secs(1));
        }
        assert_eq!(rosters.known.len(), MOST_ROSTERS);
        assert!(rosters.get(mine, start).is_none(), "the oldest made room");
    }

    #[test]
    fn nonces_look_like_snowflakes() {
        let nonce = nonce();
        assert!(nonce >> 22 > 300_000_000_000 && nonce.to_string().len() >= 18);
    }

    #[test]
    fn a_request_names_its_channel_and_only_the_window_types() {
        assert_eq!(channel_route("/channels/12/messages?limit=50"), Some((12, false)));
        assert_eq!(channel_route("/channels/12"), Some((12, false)));
        assert_eq!(channel_route("/channels/12/typing"), Some((12, true)));
        assert_eq!(channel_route("/channels/12/typing/more"), Some((12, false)));
        assert_eq!(channel_route("/users/@me/channels"), None);
        assert_eq!(channel_route("/channels/@me"), None);
    }

    fn session(client: usize, account: u64) -> Session {
        Session {
            client,
            slot: 0,
            delta: 0,
            account,
            token: Zeroizing::new(String::new()),
            agent: None,
            properties: None,
        }
    }

    /// The account `store` takes the window showing `channel` for.
    fn viewer(store: &Store, channel: u64) -> Option<u64> {
        store.viewing(Some(channel)).map(|session| session.account)
    }

    #[test]
    fn a_switch_between_two_accounts_in_one_group_is_seen_in_its_rows() {
        const GROUP: u64 = 99;
        let (first, second) = (0x7000, 0x8000);
        let mut store = Store::default();
        store.keep(session(0x10, 7));
        store.keep(session(0x20, 8));
        let start = Instant::now();
        // Both opened the group; 8 did last.
        store.asked(7, &[(GROUP, false)], Some(GROUP), start);
        store.asked(8, &[(GROUP, false)], Some(GROUP), start);
        assert_eq!(viewer(&store, GROUP), Some(8));
        assert_eq!(store.changed(), Some(8));
        // Whose client the rows are drawn with is known.
        store.owners.extend([(first, Some(7)), (second, Some(8))]);
        store.drew(second, GROUP, start);
        assert_eq!(store.changed(), None);
        // Switched to 7: nothing is asked of Discord, and the rows say so.
        store.drew(first, GROUP, start);
        assert_eq!(viewer(&store, GROUP), Some(7));
        assert_eq!(store.changed(), Some(7), "the rows are told once");
        assert_eq!(store.changed(), None);
        // What 8's client asks about the group in the background, such as
        // after it reconnects, does not make it the one shown.
        store.asked(8, &[(GROUP, false)], Some(GROUP), start);
        assert_eq!(viewer(&store, GROUP), Some(7));
        assert_eq!(store.changed(), None);
        // Another conversation is still judged by who reached it.
        store.asked(8, &[(98, false)], Some(98), start);
        assert_eq!(viewer(&store, 98), Some(8));
    }

    #[test]
    fn typing_tells_whose_a_window_is_only_where_windows_differ() {
        const GROUP: u64 = 99;
        let (first, second) = (0x7000, 0x8000);
        let mut store = Store::default();
        store.keep(session(0x10, 7));
        store.keep(session(0x20, 8));
        let start = Instant::now();
        let later = start + SETTLED;
        store.drew(first, GROUP, start);
        assert_eq!(store.next_trace(), Some((first, vec![(0x10, 7), (0x20, 8)])));
        store.tracing = false;
        assert_eq!(store.next_trace(), None, "looked through once");
        // One client seen: it may be the same for every account.
        store.asked(7, &[(GROUP, true)], Some(GROUP), later);
        assert!(store.owners.is_empty());
        store.drew(second, GROUP, later);
        assert!(store.next_trace().is_some());
        store.tracing = false;
        // Typed by 7 a moment before 8 was switched to.
        store.asked(7, &[(GROUP, true)], Some(GROUP), later);
        assert!(store.owners.is_empty());
        store.asked(8, &[(GROUP, true)], Some(GROUP), later + SETTLED);
        assert_eq!(store.owners.get(&second), Some(&Some(8)));
        assert_eq!(viewer(&store, GROUP), Some(8));
        // Said to be another's: it tells nothing from then on, and what
        // Discord is asked for does, as before.
        store.asked(7, &[(GROUP, true)], Some(GROUP), later + SETTLED);
        assert_eq!(store.owners.get(&second), Some(&None));
        assert_eq!(viewer(&store, GROUP), Some(7));
        store.asked(8, &[(GROUP, true)], Some(GROUP), later + SETTLED);
        assert_eq!(viewer(&store, GROUP), Some(8));
        // The same sign-in found again changes nothing of that.
        store.keep(session(0x28, 8));
        assert_eq!(store.owners.len(), 1);
        // A new sign-in may have a client where another's was.
        store.keep(session(0x30, 9));
        assert!(store.owners.is_empty() && store.traced.is_empty());
    }

    #[test]
    fn a_client_is_whose_rest_client_it_holds_nearest() {
        /// `words` at an address of their own, for as long as the test runs.
        fn holding(words: &[usize]) -> usize {
            let mut block = vec![0usize; 0x2000 / 8].into_boxed_slice();
            block[..words.len()].copy_from_slice(words);
            Box::leak(block).as_ptr() as usize
        }
        let (rest, other) = (holding(&[1, 1]), holding(&[1, 1]));
        let clients = [(rest, 7), (other, 8)];
        // Each request may bring a handle of its own to the same client.
        let (first, second) = (holding(&[rest, 5]), holding(&[rest, 6]));
        assert_eq!((shared(first), shared(second), shared(holding(&[other]))), (rest, rest, other));
        assert_eq!(shared(rest), rest, "no handle: its first word is a count");
        assert_eq!(holder(holding(&[1, 1, 5, rest]), &clients), Some(7));
        assert_eq!(holder(holding(&[1, 1, 5, other + 16]), &clients), Some(8), "a plain reference");
        // Held by something it holds; the list of every client is farther.
        let client = holding(&[1, 1, holding(&[rest])]);
        let everyone = holding(&[client, holding(&[1, 1, holding(&[other])])]);
        assert_eq!(holder(holding(&[1, 1, holding(&[rest]), everyone]), &clients), Some(7));
        // Read on into the next client, which is laid out alike.
        assert_eq!(holder(holding(&[1, 1, rest, 5, 1, 1, other]), &clients), Some(7));
        let (own, next) = (holding(&[5, other]), holding(&[5, rest]));
        assert_eq!(holder(holding(&[1, 1, own, 5, 1, 1, next]), &clients), Some(8));
        // As near to both, or to neither.
        assert_eq!(holder(holding(&[1, 1, holding(&[rest, other])]), &clients), None);
        assert_eq!(holder(holding(&[1, 1, holding(&[5])]), &clients), None);
        assert_eq!(holder(0x1_0000_0000_0008, &clients), None, "nothing there");
    }

    #[test]
    fn an_account_that_cannot_see_a_channel_is_not_asked_as_again() {
        const CHAT: u64 = 99;
        let mut store = Store::default();
        store.keep(session(0x10, 7));
        store.keep(session(0x20, 8));
        store.asked(7, &[(CHAT, false)], Some(CHAT), Instant::now());
        store.owners.insert(0x7000, Some(8));
        store.drew(0x7000, CHAT, Instant::now());
        assert_eq!(viewer(&store, CHAT), Some(8));
        store.refuse(8, CHAT);
        assert_eq!(viewer(&store, CHAT), Some(7));
        assert_eq!(store.of_channel(CHAT).map(|session| session.account), Some(7));
        // Also where nothing else says who can, and not with nobody left.
        store.channels.clear();
        assert_eq!(viewer(&store, CHAT), Some(7));
        store.refuse(7, CHAT);
        assert!(viewer(&store, CHAT).is_some());
        // Phoenix asking as it means that it can by now.
        store.asked(8, &[(CHAT, false)], Some(CHAT), Instant::now());
        assert_eq!(viewer(&store, CHAT), Some(8));
    }

    #[test]
    fn every_signed_in_account_keeps_its_own_session() {
        let mut store = Store::default();
        store.keep(session(0x10, 7));
        store.keep(session(0x20, 8));
        // The first account found stays the one shown until the window
        // asks for another.
        assert_eq!(store.shown().map(|session| session.account), Some(7));
        assert_eq!(store.of_account(8).map(|session| session.client), Some(0x20));
        // A channel goes to the account whose client asked about it.
        store.channels.insert(99, 8);
        assert_eq!(store.of_channel(99).map(|session| session.account), Some(8));
        assert_eq!(store.of_channel(98).map(|session| session.account), Some(7));
        // Signing in again replaces only that account's session.
        store.keep(session(0x30, 8));
        assert_eq!(store.sessions.len(), 2);
        assert_eq!(store.of_channel(99).map(|session| session.client), Some(0x30));
        // A client that signs in as another account drops its old session.
        store.keep(session(0x10, 9));
        assert_eq!(store.sessions.iter().map(|session| session.account).collect::<Vec<_>>(), [8, 9]);
        for account in 100..100 + MOST_SESSIONS as u64 {
            store.keep(session(account as usize, account));
        }
        assert_eq!(store.sessions.len(), MOST_SESSIONS);
    }
}
