//! Messages only this client shows (`protoncord.chat`'s `show_local`,
//! `update_local` and `hide_local`): a plugin's answer for the user alone,
//! shown in chat as Discord shows an app's ephemeral answer, "Only you can
//! see this" with Dismiss. Discord never has them.
//!
//! Phoenix puts a message in chat when its gateway handler for
//! `MESSAGE_CREATE` applies the dispatch (see `events.rs`): `fn(out, store,
//! &Dispatch, effects)` parses the JSON, changes the client state `store`
//! and adds what the views must learn to `effects`, a `Vec` its caller
//! applies afterwards. `out` is the handler's `Result<(), Error>`, 0x60
//! bytes, `Ok` being a first word of -2. The host makes dispatches of its
//! own and hands them to the same handlers on the thread applying a
//! dispatch from Discord, with that dispatch's store and effects, just
//! before its handler runs: Phoenix then shows them as it shows any.
//!
//! A dispatch comes whenever Discord sends one. When none has come a moment
//! after a local message is asked for, the host sends the account's
//! presence again as it is (`presence.rs`), which Discord answers with
//! `SESSIONS_REPLACE`, at most every `ASK_SPACING`.
//!
//! The message has the ephemeral flag, which Phoenix draws with "Only you
//! can see this" and Dismiss, which takes it away. Its author is a bot of
//! the plugin's, with an ID made from the plugin's ID and the name it shows,
//! that Discord knows nothing of. An edit leaves no "(edited)": the message
//! is given again whole, with new text.

use protoncord_phoenix_api::{DENIED, INVALID_ARGUMENT, NOT_FOUND, Status, UNSUPPORTED};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::c_void,
    sync::{
        Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The longest text a local message has, in bytes.
pub(crate) const MOST_TEXT: usize = 4000;
/// The longest name it is shown from, in characters.
const MOST_NAME: usize = 32;
/// Discord's flag for a message only its reader sees.
const EPHEMERAL: u64 = 1 << 6;
/// The start of Discord's snowflake clock, in Unix milliseconds.
const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
/// The most local messages the host remembers, to change or take away.
const MOST_SHOWN: usize = 256;
/// How long a local message waits for a dispatch before the host asks for
/// one, how far apart it asks, and how long it waits in all.
const ASK_AFTER: Duration = Duration::from_millis(150);
const ASK_SPACING: Duration = Duration::from_secs(3);
const GIVE_UP: Duration = Duration::from_secs(60);
/// `Ok(())` in a handler's `out`.
const HANDLER_OK: u64 = 0xffff_ffff_ffff_fffe;

/// A local message the host showed.
#[derive(Clone)]
struct Shown {
    owner: String,
    channel: u64,
    guild: Option<u64>,
    author: u64,
    name: String,
    content: String,
    timestamp: String,
}

/// A dispatch of the host's, waiting for a thread applying Discord's.
struct Pending {
    name: &'static str,
    channel: u64,
    message: u64,
    data: String,
    since: Instant,
}

struct State {
    shown: BTreeMap<u64, Shown>,
    order: VecDeque<u64>,
    pending: VecDeque<Pending>,
}

static STATE: Mutex<State> = Mutex::new(State { shown: BTreeMap::new(), order: VecDeque::new(), pending: VecDeque::new() });
/// Whether any dispatch waits: read on each of Phoenix's dispatches.
static WAITING: AtomicBool = AtomicBool::new(false);
static WAKE: Condvar = Condvar::new();
static ASKER: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(0);
/// For the log when a message waits long: the dispatches asked for, those
/// that came while one waited, and how often one was kept for another
/// account's client state.
static ASKED: AtomicU64 = AtomicU64::new(0);
static CAME: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);
/// How long a message waits before the log says why.
const SAY_AFTER: Duration = Duration::from_secs(5);

/// What a plugin asks a local message to be: its text, and the name it is
/// shown from.
fn read_local(local: &str, needs_text: bool) -> Result<(Option<String>, Option<String>), Status> {
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(local) else { return Err(INVALID_ARGUMENT) };
    let mut content = None;
    let mut name = None;
    for (key, value) in &fields {
        match (key.as_str(), value) {
            ("content", Value::String(text)) if !text.trim().is_empty() && text.len() <= MOST_TEXT => content = Some(text.clone()),
            ("name", Value::String(text)) => {
                let text = text.trim();
                if text.is_empty() || text.chars().count() > MOST_NAME || text.chars().any(char::is_control) {
                    return Err(INVALID_ARGUMENT);
                }
                name = Some(text.to_owned());
            }
            _ => return Err(INVALID_ARGUMENT),
        }
    }
    if needs_text && content.is_none() {
        return Err(INVALID_ARGUMENT);
    }
    Ok((content, name))
}

/// Shows a local message in `channel` from `owner`, the plugin named
/// `plugin_name`; its ID.
pub(crate) fn show(owner: &str, plugin_name: &str, channel: u64, local: &str) -> Result<u64, Status> {
    if channel == 0 {
        return Err(INVALID_ARGUMENT);
    }
    let (content, name) = read_local(local, true)?;
    available()?;
    let name = name.unwrap_or_else(|| plugin_name.chars().take(MOST_NAME).collect());
    let now = now_ms();
    let id = snowflake(now);
    let shown = Shown {
        owner: owner.to_owned(),
        channel,
        guild: crate::members::server_of(channel),
        author: author_id(owner, &name),
        name,
        content: content.unwrap_or_default(),
        timestamp: timestamp(now),
    };
    let data = message(id, &shown).to_string();
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    state.shown.insert(id, shown);
    state.order.push_back(id);
    while state.order.len() > MOST_SHOWN {
        if let Some(old) = state.order.pop_front() {
            state.shown.remove(&old);
        }
    }
    queue(&mut state, Pending { name: "MESSAGE_CREATE", channel, message: id, data, since: Instant::now() });
    Ok(id)
}

/// Gives one of `owner`'s local messages new text, or a new name.
pub(crate) fn update(owner: &str, channel: u64, message_id: u64, local: &str) -> Result<(), Status> {
    let (content, name) = read_local(local, false)?;
    available()?;
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let shown = state.shown.get_mut(&message_id).filter(|shown| shown.channel == channel).ok_or(NOT_FOUND)?;
    if shown.owner != owner {
        return Err(DENIED);
    }
    if let Some(content) = content {
        shown.content = content;
    }
    if let Some(name) = name {
        shown.author = author_id(owner, &name);
        shown.name = name;
    }
    let data = message(message_id, shown).to_string();
    // A newer text replaces one not shown yet.
    let waiting = state.pending.iter_mut().find(|pending| pending.message == message_id && pending.name == "MESSAGE_UPDATE");
    if let Some(waiting) = waiting {
        waiting.data = data;
        return Ok(());
    }
    queue(&mut state, Pending { name: "MESSAGE_UPDATE", channel, message: message_id, data, since: Instant::now() });
    Ok(())
}

/// Takes one of `owner`'s local messages away.
pub(crate) fn hide(owner: &str, channel: u64, message_id: u64) -> Result<(), Status> {
    available()?;
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let shown = state.shown.get(&message_id).filter(|shown| shown.channel == channel).ok_or(NOT_FOUND)?;
    if shown.owner != owner {
        return Err(DENIED);
    }
    let mut data = json!({"id": message_id.to_string(), "channel_id": channel.to_string()});
    if let Some(guild) = shown.guild {
        data["guild_id"] = guild.to_string().into();
    }
    state.shown.remove(&message_id);
    state.order.retain(|&id| id != message_id);
    state.pending.retain(|pending| pending.message != message_id || pending.name == "MESSAGE_CREATE");
    // One never shown is simply not shown.
    if let Some(at) = state.pending.iter().position(|pending| pending.message == message_id) {
        state.pending.remove(at);
        WAITING.store(!state.pending.is_empty(), Ordering::Release);
        return Ok(());
    }
    queue(&mut state, Pending { name: "MESSAGE_DELETE", channel, message: message_id, data: data.to_string(), since: Instant::now() });
    Ok(())
}

/// Whether this build lets the host hand Phoenix a message.
fn available() -> Result<(), Status> {
    match crate::events::handler("MESSAGE_CREATE") {
        Some(_) => Ok(()),
        None => Err(UNSUPPORTED),
    }
}

fn queue(state: &mut State, pending: Pending) {
    state.pending.push_back(pending);
    WAITING.store(true, Ordering::Release);
    WAKE.notify_one();
    if !ASKER.swap(true, Ordering::AcqRel)
        && std::thread::Builder::new().name("protoncord-local-messages".into()).spawn(ask).is_err()
    {
        ASKER.store(false, Ordering::Release);
    }
}

/// Asks Discord for a dispatch while local messages wait for one.
fn ask() {
    let mut asked: Option<Instant> = None;
    let mut told = false;
    let mut said = false;
    loop {
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        if state.pending.is_empty() {
            said = false;
        }
        while state.pending.is_empty() {
            state = WAKE.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        if !said && state.pending.front().is_some_and(|pending| pending.since.elapsed() > SAY_AFTER) {
            said = true;
            crate::log(
                "chat",
                "WARN",
                &format!(
                    "a local message has waited {} s: {} dispatches asked for, {} came, {} times kept for another account",
                    SAY_AFTER.as_secs(),
                    ASKED.load(Ordering::Relaxed),
                    CAME.load(Ordering::Relaxed),
                    HELD.load(Ordering::Relaxed)
                ),
            );
        }
        // Those waiting too long are dropped: Discord is not connected.
        let before = state.pending.len();
        state.pending.retain(|pending| pending.since.elapsed() < GIVE_UP);
        if state.pending.len() != before {
            crate::log("chat", "WARN", "local messages were dropped: no dispatch came to show them with");
        }
        WAITING.store(!state.pending.is_empty(), Ordering::Release);
        let oldest = state.pending.front().map(|pending| pending.since.elapsed());
        drop(state);
        let Some(oldest) = oldest else { continue };
        if oldest < ASK_AFTER {
            std::thread::sleep(ASK_AFTER - oldest);
            continue;
        }
        if asked.is_some_and(|at| at.elapsed() < ASK_SPACING) {
            std::thread::sleep(ASK_SPACING.saturating_sub(asked.map_or(Duration::ZERO, |at| at.elapsed())));
            continue;
        }
        asked = Some(Instant::now());
        match crate::presence::ask_for_dispatch() {
            Ok(()) => {
                ASKED.fetch_add(1, Ordering::Relaxed);
                told = false;
            }
            Err(why) if !told => {
                crate::log("chat", "INFO", &format!("local messages wait for Discord's next dispatch: {why}"));
                told = true;
            }
            Err(_) => {}
        }
    }
}

/// Hands Phoenix the host's waiting dispatches for channels in `store`.
///
/// # Safety
/// `store` and `effects` must be what Phoenix gives the handler of the
/// dispatch it is applying, on the thread applying it, before the handler
/// has started.
pub(crate) unsafe fn apply(store: usize, effects: *mut c_void) {
    if !WAITING.load(Ordering::Acquire) || store < 0x10000 || effects.is_null() {
        return;
    }
    // Nothing unwinds into Phoenix's thread.
    // SAFETY: as the caller promised.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { apply_due(store, effects) }));
}

/// [`apply`], once something waits.
///
/// # Safety
/// As for [`apply`].
unsafe fn apply_due(store: usize, effects: *mut c_void) {
    let due: VecDeque<Pending> = {
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let (due, kept): (VecDeque<Pending>, VecDeque<Pending>) = std::mem::take(&mut state.pending).into_iter().partition(|pending| in_store(store, pending.channel));
        CAME.fetch_add(1, Ordering::Relaxed);
        if !kept.is_empty() {
            HELD.fetch_add(1, Ordering::Relaxed);
        }
        state.pending = kept;
        WAITING.store(!state.pending.is_empty(), Ordering::Release);
        due
    };
    for pending in due {
        let Some(handler) = crate::events::handler(pending.name) else { continue };
        let dispatch = crate::events::Dispatch {
            name: pending.name.as_ptr(),
            name_len: pending.name.len(),
            data: pending.data.as_ptr(),
            data_len: pending.data.len(),
        };
        let mut out = [0u64; 16];
        // SAFETY: Phoenix's handler for this name, with the store and
        // effects of the dispatch being applied, as Phoenix calls it; the
        // dispatch and its text live for the call.
        unsafe { handler(out.as_mut_ptr(), store as *const c_void, &dispatch, effects) };
        if out[0] != HANDLER_OK {
            // What the error owns is left: it is small, and rare.
            crate::log("chat", "WARN", &format!("Phoenix did not take a local {}", pending.name));
        }
    }
}

/// Whether a local message for `channel` goes to the client state `store`:
/// the one that has the channel, or the one applying a dispatch when none
/// is known to.
fn in_store(store: usize, channel: u64) -> bool {
    match crate::members::has_channel(store, channel) {
        Some(true) | None => true,
        Some(false) => !crate::events::stores().any(|other| other != store && crate::members::has_channel(other, channel) == Some(true)),
    }
}

/// The message Discord would send for a local message.
fn message(id: u64, shown: &Shown) -> Value {
    let mut message = json!({
        "id": id.to_string(),
        "channel_id": shown.channel.to_string(),
        "type": 0,
        "flags": EPHEMERAL,
        "content": shown.content,
        "timestamp": shown.timestamp,
        "edited_timestamp": null,
        "tts": false,
        "pinned": false,
        "mention_everyone": false,
        "mentions": [],
        "mention_roles": [],
        "attachments": [],
        "embeds": [],
        "components": [],
        "author": {
            "id": shown.author.to_string(),
            "username": shown.name,
            "global_name": shown.name,
            "discriminator": "0000",
            "avatar": null,
            "bot": true,
            "public_flags": 0,
        },
    });
    if let Some(guild) = shown.guild {
        message["guild_id"] = guild.to_string().into();
    }
    message
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// A message ID for now, as Discord's clock would give it.
fn snowflake(now_ms: u64) -> u64 {
    let low = NEXT.fetch_add(1, Ordering::Relaxed) & 0xfff;
    // The process and worker bits, which no real message of this moment
    // shares with it, from the time's own nanoseconds.
    let worker = u64::from(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.subsec_nanos()) & 0x3ff);
    (now_ms.saturating_sub(DISCORD_EPOCH_MS) << 22) | (worker << 12) | low
}

/// The bot a plugin's local messages under `name` are from: an ID in the
/// far future of Discord's clock, which no account has.
fn author_id(owner: &str, name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in owner.bytes().chain([0]).chain(name.bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    0x7f00_0000_0000_0000 | (hash & 0x00ff_ffff_ffff_ffff)
}

/// Unix milliseconds as Discord writes times, `2026-12-19T05:20:00.123000+00:00`.
fn timestamp(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64;
    let rest = ms % 86_400_000;
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z - era * 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let (hour, minute, second, milli) = (rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}000+00:00")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_written_as_discord_writes_them() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00.000000+00:00");
        assert_eq!(timestamp(1_797_654_960_123), "2026-12-19T04:36:00.123000+00:00");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29T00:00:00.000000+00:00");
    }

    #[test]
    fn ids_are_of_now_and_authors_are_no_one() {
        let now = 1_797_654_960_000;
        let id = snowflake(now);
        assert_eq!((id >> 22) + DISCORD_EPOCH_MS, now);
        assert_ne!(snowflake(now), id);
        let author = author_id("protonncord.agents", "claude");
        assert_eq!(author, author_id("protonncord.agents", "claude"));
        assert_ne!(author, author_id("protonncord.agents", "grok"));
        assert!(author >> 56 == 0x7f, "far past any account's ID");
    }

    #[test]
    fn a_plugin_asks_for_text_and_a_name_only() {
        assert_eq!(read_local(r#"{"content":"hi","name":"claude"}"#, true), Ok((Some("hi".into()), Some("claude".into()))));
        assert_eq!(read_local(r#"{"name":"claude"}"#, true), Err(INVALID_ARGUMENT), "a new one needs text");
        assert_eq!(read_local(r#"{"name":"claude"}"#, false), Ok((None, Some("claude".into()))));
        assert_eq!(read_local(r#"{"content":"hi","flags":0}"#, true), Err(INVALID_ARGUMENT));
        assert_eq!(read_local(r#"{"content":"   "}"#, true), Err(INVALID_ARGUMENT));
        assert_eq!(read_local(&format!(r#"{{"content":"{}"}}"#, "x".repeat(MOST_TEXT + 1)), true), Err(INVALID_ARGUMENT));
        assert_eq!(read_local(r#"{"content":"hi","name":"a\nb"}"#, true), Err(INVALID_ARGUMENT));
    }

    #[test]
    fn the_message_is_ephemeral_and_from_the_plugin() {
        let shown = Shown {
            owner: "p".into(),
            channel: 20,
            guild: Some(30),
            author: 7,
            name: "claude".into(),
            content: "hi".into(),
            timestamp: timestamp(0),
        };
        let message = message(5, &shown);
        assert_eq!(message["flags"], EPHEMERAL);
        assert_eq!((message["id"].as_str(), message["channel_id"].as_str(), message["guild_id"].as_str()), (Some("5"), Some("20"), Some("30")));
        assert_eq!((message["author"]["username"].as_str(), message["author"]["bot"].as_bool()), (Some("claude"), Some(true)));
        assert!(message["edited_timestamp"].is_null(), "no (edited) on a new text");
    }
}
