//! What a test keeps between the account and the Phoenix it starts. A test
//! Phoenix is signed in as the account the user's own Phoenix is, and two
//! things about that account get in a test's way: the client theme it has,
//! and that starting a call from a test would be a real call. Each is
//! switched by a variable the test sets, and neither reaches Discord.
//!
//! `PROTONCORD_TEST_PLAIN_THEME`. An account with one of Discord's own
//! client themes (a gradient) has every test Phoenix draw that, and never
//! a standard theme, which most accounts have. Phoenix reads the look from
//! the account's settings, a protobuf it decodes with prost: every field of
//! `AppearanceSettings` goes through `merge_field(&mut self, tag,
//! wire_type, buf, ctx)`, which hands a tag the message does not have to
//! prost's `skip_field`. Under the test `client_theme_settings`, field 3,
//! is given another tag there, so it is skipped: Phoenix believes the
//! account has no client theme and draws its standard one. The account's
//! settings are as they were, and no request that would write them leaves
//! (`/users/@me/settings-proto/*` is stopped, see `requests.rs`), since
//! Phoenix would write the appearance it holds. Phoenix also keeps what it
//! decoded, in its data folder's `cache.sqlite`, and does not ask Discord
//! for settings it has: the theme is skipped only in a data folder with a
//! file named `throwaway` in it, which the test makes as a copy for the
//! one run.
//!
//! `PROTONCORD_TEST_NO_VOICE`. The voice panel shows once the account
//! starts a call, which would ring someone and take the account out of any
//! call it is in elsewhere. Phoenix starts one with a gateway command,
//! opcode 4 with the channel to join, and every command's text passes
//! `presence.rs`'s hook: under the test the command leaves with no channel
//! in it, which says only that this Phoenix is in no call. Phoenix sends
//! that itself each time it starts and when a call is hung up, and those
//! leave as they are. The requests that ring a call are stopped as well.
//! Phoenix shows the panel of a call it is connecting to, and Discord
//! never hears of one.
//!
//! A command whose text cannot be read leaves as a heartbeat, since it
//! might start a call. Discord answers a heartbeat that is not Phoenix's
//! own by closing the connection, and Phoenix signs in again: it is the
//! last resort, and no command Phoenix sends comes to it.

use crate::{log, requests};
use protoncord_hook::Image;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

const PLAIN_THEME: &str = "PROTONCORD_TEST_PLAIN_THEME";
const NO_VOICE: &str = "PROTONCORD_TEST_NO_VOICE";
/// Phoenix's variable for its data folder, and the file that marks a copy
/// of one made for a single run.
const DATA_DIR: &str = "LIBDISCORD_DATA_DIR";
const THROWAWAY: &str = "throwaway";

/// The names prost keeps for its errors: the message's, then its fields'.
const FIELDS: &[u8] = b"AppearanceSettingsthemeclient_theme_settings";
/// Where `client_theme_settings` starts in that run.
const FIELD_AT: usize = b"AppearanceSettingstheme".len();
/// The field's tag, and one the message does not have.
const CLIENT_THEME: u32 = 3;
const NO_FIELD: usize = 0x7ff;
/// The gateway's opcode for a voice state update, and what leaves in place
/// of a command that cannot be read: a heartbeat with no sequence number.
const VOICE_STATE: u64 = 4;
const HEARTBEAT: &str = r#"{"d":null,"op":1}"#;
/// Whose the stopped requests are, among the plugins' rules.
const OWNER: u64 = u64::MAX - 1;

static MERGE: AtomicUsize = AtomicUsize::new(0);
static SKIPPED: AtomicBool = AtomicBool::new(false);
static VOICE_HELD: AtomicBool = AtomicBool::new(false);
static PASSING: AtomicBool = AtomicBool::new(false);

type Merge = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize;

/// `AppearanceSettings::merge_field`, with the client theme's field given
/// a tag the message does not have.
unsafe extern "C" fn merge_field(message: usize, tag: usize, wire_type: usize, buffer: usize, context: usize) -> usize {
    // SAFETY: installed only once MERGE holds the original.
    let original: Merge = unsafe { std::mem::transmute(MERGE.load(Ordering::Acquire)) };
    let tag = if tag as u32 == CLIENT_THEME {
        if !SKIPPED.swap(true, Ordering::Relaxed) {
            log("test-account", "INFO", "the account's client theme was not read");
        }
        NO_FIELD
    } else {
        tag
    };
    // SAFETY: Phoenix's own arguments; an unknown tag has prost skip the
    // field's value, whatever it is.
    unsafe { original(message, tag, wire_type, buffer, context) }
}

/// The one function that names `client_theme_settings` in an error.
fn find_merge(image: &Image) -> Result<usize, String> {
    let fields: Vec<usize> = image.find_data(FIELDS).into_iter().map(|run| run + FIELD_AT).collect();
    if fields.is_empty() {
        return Err("Phoenix has no AppearanceSettings".into());
    }
    let functions: BTreeSet<usize> = image
        .lea_references(&fields)
        .into_iter()
        .filter_map(|(_, site)| image.function(site))
        .map(|(start, _)| start)
        .collect();
    let functions: Vec<usize> = functions.into_iter().collect();
    let [function] = functions[..] else {
        return Err("no one function reads AppearanceSettings".into());
    };
    match protoncord_hook::arguments::arguments(image, function) {
        Some(5) => Ok(function),
        other => Err(format!("the function reading AppearanceSettings takes {other:?} arguments, not 5")),
    }
}

/// What leaves in place of a gateway command's text under a test that
/// keeps the account out of voice: a voice state update that joins a
/// channel leaves joining none.
pub(crate) fn held_back(text: &str) -> Option<String> {
    if !VOICE_HELD.load(Ordering::Relaxed) {
        return None;
    }
    if !PASSING.swap(true, Ordering::Relaxed) {
        log("test-account", "INFO", "gateway commands pass the host; voice state updates are held back");
    }
    let held = held_back_of(text);
    match held.as_deref() {
        Some(HEARTBEAT) => log("test-account", "ERROR", "a gateway command could not be read and left as a heartbeat"),
        Some(_) => log("test-account", "INFO", "held back a voice state update"),
        None => {}
    }
    held
}

fn held_back_of(text: &str) -> Option<String> {
    let Ok(mut command) = serde_json::from_str::<Value>(text) else {
        return Some(HEARTBEAT.to_owned());
    };
    let Some(op) = command.get("op").and_then(Value::as_u64) else {
        return Some(HEARTBEAT.to_owned());
    };
    if op != VOICE_STATE {
        return None;
    }
    // In no channel already: what Phoenix says as it starts and hangs up.
    let Some(state) = command.get_mut("d").and_then(Value::as_object_mut) else {
        return Some(HEARTBEAT.to_owned());
    };
    if state.get("channel_id").is_some_and(Value::is_null) {
        return None;
    }
    state.insert("channel_id".to_owned(), Value::Null);
    if state.contains_key("guild_id") {
        state.insert("guild_id".to_owned(), Value::Null);
    }
    Some(command.to_string())
}

/// Sets up what the test asked for, before Phoenix starts.
pub fn install() {
    if !crate::test_input::testing() {
        return;
    }
    let mut plain = std::env::var_os(PLAIN_THEME).is_some();
    if plain && !std::env::var_os(DATA_DIR).is_some_and(|data| std::path::Path::new(&data).join(THROWAWAY).is_file()) {
        log("test-account", "ERROR", "the account's client theme is still read: Phoenix's data folder is not a throwaway copy");
        plain = false;
    }
    let no_voice = std::env::var_os(NO_VOICE).is_some();
    let mut stopped = Vec::new();
    if plain {
        stopped.push("/users/@me/settings-proto/*");
        let hooked = Image::main_module().and_then(|image| {
            let function = find_merge(&image)?;
            // SAFETY: Phoenix has not started, so nothing runs the function;
            // the detour has its signature and passes every argument on.
            let original = unsafe { protoncord_hook::hook(&image, function, protoncord_hook::detour!(merge_field, 5))? };
            MERGE.store(original, Ordering::Release);
            Ok(())
        });
        match hooked {
            Ok(()) => log("test-account", "INFO", "Phoenix draws its standard theme: the account's client theme is skipped"),
            Err(error) => log("test-account", "ERROR", &format!("the account's client theme is still read: {error}")),
        }
    }
    if no_voice {
        stopped.extend(["/channels/*/call", "/channels/*/call/ring", "/channels/*/call/stop-ringing"]);
        VOICE_HELD.store(true, Ordering::Release);
    }
    let rules: Vec<requests::Rule> = stopped.iter().filter_map(|route| requests::Rule::new(route, requests::STOP)).collect();
    if rules.len() != stopped.len() {
        log("test-account", "ERROR", "a request the test stops could not be named");
    }
    if !rules.is_empty() {
        requests::set(OWNER, rules);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_voice_state_updates_and_the_unreadable_are_held_back() {
        // Joining a channel leaves joining none, with the rest as it was.
        let held = held_back_of(r#"{"d":{"guild_id":"7","channel_id":"5","self_mute":true},"op":4}"#).unwrap();
        let held: Value = serde_json::from_str(&held).unwrap();
        assert_eq!(held, serde_json::json!({ "op": 4, "d": { "guild_id": null, "channel_id": null, "self_mute": true } }));
        let held = held_back_of(r#"{"op":4,"d":{"channel_id":"5"}}"#).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&held).unwrap(), serde_json::json!({ "op": 4, "d": { "channel_id": null } }));
        // In no channel: as Phoenix sends it when it starts and hangs up.
        assert_eq!(held_back_of(r#"{"op":4,"d":{"guild_id":null,"channel_id":null,"self_mute":false}}"#), None);
        // Whatever cannot be read might be one.
        assert_eq!(held_back_of("{").as_deref(), Some(HEARTBEAT));
        assert_eq!(held_back_of(r#"{"d":{}}"#).as_deref(), Some(HEARTBEAT));
        assert_eq!(held_back_of(r#"{"op":4}"#).as_deref(), Some(HEARTBEAT));
        assert_eq!(held_back_of(r#"{"op":4,"d":{}}"#).map(|held| serde_json::from_str::<Value>(&held).unwrap()), Some(serde_json::json!({ "op": 4, "d": { "channel_id": null } })));
        // A presence, a heartbeat and an identify leave as they are.
        assert_eq!(held_back_of(r#"{"d":{"activities":[],"status":"online"},"op":3}"#), None);
        assert_eq!(held_back_of(r#"{"d":41,"op":1}"#), None);
        assert_eq!(held_back_of(r#"{"d":{"token":"x"},"op":2}"#), None);
        // A heartbeat is itself a command Discord takes.
        assert_eq!(held_back_of(HEARTBEAT), None);
    }

    #[test]
    fn the_stopped_requests_are_routes() {
        for route in ["/users/@me/settings-proto/*", "/channels/*/call", "/channels/*/call/ring", "/channels/*/call/stop-ringing"] {
            assert!(requests::Rule::new(route, requests::STOP).is_some(), "{route}");
        }
    }
}
