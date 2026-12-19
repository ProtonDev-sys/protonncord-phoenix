//! The signed-in Discord sessions, borrowed from Phoenix's own REST clients
//! so the host can make the few API calls plugins are allowed: DM metadata,
//! history pages, ciphertext posts and encrypted uploads.
//!
//! Phoenix keeps every signed-in account connected, and each has its own
//! REST client making requests at any time. The host keeps one session per
//! account and tells which one Phoenix's window shows by what the window
//! itself asks for (see `note`); another account's requests never change it.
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
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex, PoisonError},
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
const API: &str = "/api/v9";
/// Discord's own default when the client's user agent is not found.
const FALLBACK_AGENT: &str = "Discord-Native";

/// DM and group DM: the only conversations plugins may reach.
pub(crate) const DM: u64 = 1;
pub(crate) const GROUP_DM: u64 = 3;

struct Session {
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
    /// The accounts whose sessions the log has reported.
    announced: HashSet<u64>,
    /// Channel kinds never change, so each is fetched once.
    kinds: HashMap<u64, u64>,
    /// The account whose client last made a request about each channel.
    channels: HashMap<u64, u64>,
}

impl Store {
    /// The session of the account Phoenix's window shows: the one that
    /// reaches the conversation in its chat pane, else the one `note` last
    /// saw the window ask for, else the one found last.
    fn shown(&self) -> Option<&Session> {
        crate::chat::shown()
            .and_then(|channel| self.channels.get(&channel))
            .or(self.focused.as_ref())
            .and_then(|&account| self.of_account(account))
            .or_else(|| self.sessions.last())
    }

    fn of_account(&self, account: u64) -> Option<&Session> {
        self.sessions.iter().find(|session| session.account == account)
    }

    /// The session of the account Phoenix's own requests about `channel`
    /// were last made for, else the one Phoenix's window shows.
    fn of_channel(&self, channel: u64) -> Option<&Session> {
        self.channels
            .get(&channel)
            .and_then(|&account| self.of_account(account))
            .or_else(|| self.shown())
    }

    /// Keeps `session` as its account's, in place of any earlier one of
    /// that account or that client.
    fn keep(&mut self, session: Session) {
        let (account, client) = (session.account, session.client);
        self.sessions.retain(|old| old.account != account && old.client != client);
        if self.sessions.len() >= MOST_SESSIONS {
            self.sessions.remove(0);
        }
        self.sessions.push(session);
        self.failed.remove(&client);
        if self.focused.is_none() {
            self.focused = Some(account);
        }
    }
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(Mutex::default);

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Called with the REST builder's client argument, which points at the
/// client configuration, on every Discord request. Cheap when nothing
/// changed: one re-read of the client's remembered token. Searching runs on
/// its own thread, since heavy work on Phoenix's request threads
/// destabilizes it.
pub(crate) fn observe(client: usize) {
    if !plausible(client) {
        return;
    }
    let mut guard = store();
    if let Some(index) = guard.sessions.iter().position(|session| session.client == client) {
        if still_there(&guard.sessions[index]) {
            announce(&mut guard);
            return;
        }
        // Signed out, or signed in again with a new token.
        guard.sessions.remove(index);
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
        });
    if spawned.is_err() {
        store().scanning = false;
    }
}

/// Whether more than one account is signed in, so that which one Phoenix's
/// window shows matters.
pub(crate) fn several() -> bool {
    store().sessions.len() > 1
}

/// Notes the routes of a request `client` made: each channel it is about
/// is one `client`'s account reaches. Only Phoenix's window asks about the
/// conversation its chat pane shows, and only it sends typing indicators:
/// the account such a request is made for is the one the window shows.
pub(crate) fn note(client: usize, paths: &[String]) {
    let routes: Vec<(u64, bool)> = paths.iter().filter_map(|path| channel_route(path)).collect();
    if routes.is_empty() {
        return;
    }
    let shown = crate::chat::shown();
    let mut store = store();
    let Some(account) = store.sessions.iter().find(|session| session.client == client).map(|session| session.account)
    else {
        return;
    };
    if store.channels.len() >= MOST_CHANNELS {
        store.channels.clear();
    }
    for &(channel, _) in &routes {
        store.channels.insert(channel, account);
    }
    let window = routes.iter().any(|&(channel, typing)| typing || Some(channel) == shown);
    if window && store.focused.replace(account) != Some(account) {
        drop(store);
        crate::log("session", "INFO", &format!("Phoenix shows account {account}"));
        // Rows another account could not open may be this one's.
        crate::projection::retry_unopened();
    }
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

/// The account a request about `channel` is made as: the one Phoenix's own
/// requests about it were last made for, else the one its window shows.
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
        if let Some(&(_, account)) = clients.iter().find(|&&(client, _)| client == word) {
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
    let (account, headers) = {
        let store = store();
        let session = match channel_route(path) {
            Some((channel, _)) => store.of_channel(channel),
            None => store.shown(),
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
    let (status, response) = api(method, path, body)?;
    if (200..300).contains(&status) {
        Ok(response)
    } else {
        Err(format!("Discord answered {method} with HTTP {status}"))
    }
}

/// A DM or group DM's channel object, and its kind.
pub(crate) fn dm_channel(channel: u64) -> Result<(u64, Value), String> {
    let body = json("GET", &format!("/channels/{channel}"), None)?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| "invalid channel JSON")?;
    let kind = value["type"].as_u64().ok_or("channel has no type")?;
    store().kinds.insert(channel, kind);
    if kind == DM || kind == GROUP_DM {
        Ok((kind, value))
    } else {
        Err("not a DM or group DM".into())
    }
}

/// Whether `channel` is a DM or group DM, from the cache when known.
pub(crate) fn is_dm(channel: u64) -> Result<bool, String> {
    if let Some(&kind) = store().kinds.get(&channel) {
        return Ok(kind == DM || kind == GROUP_DM);
    }
    match dm_channel(channel) {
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

    #[test]
    fn every_signed_in_account_keeps_its_own_session() {
        let session = |client, account| Session {
            client,
            slot: 0,
            delta: 0,
            account,
            token: Zeroizing::new(String::new()),
            agent: None,
            properties: None,
        };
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
