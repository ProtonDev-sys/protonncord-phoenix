//! `protoncord.presence`: the activities the account shows, as Phoenix sends
//! them to Discord's gateway.
//!
//! Phoenix sends the account's status and activities as a gateway command,
//! opcode 3. Every command goes through one function, `fn(out: &mut String,
//! command) -> &mut String`, that turns it into a `serde_json::Value` and
//! writes `{"d": ..., "op": n}` as text; the gateway sends that text. The
//! host lets each plugin's hook change the presence's `activities` in that
//! text, so every activity Phoenix sends passes the hooks, and a plugin can
//! add its own.
//!
//! The function is found from serde's run of the presence's field names,
//! `"PresenceUpdate" "status" "since" "activities" "afk"`: one function
//! loads it, the presence's serializer. Of its callers, the one that turns
//! commands into values has a caller writing `"op"` and `"d"` as the keys of
//! a map: the function hooked.
//!
//! 2.0.101989 writes each command straight as JSON text, without a
//! `serde_json::Value`: the function hooked matches the command and calls,
//! with the command's opcode, a writer of its own for each kind (`fn(out,
//! op: u8, d: &T) -> out`), which writes `{"op":..,"d":..}` with a function
//! naming `"op"` and `"d"` that calls the kind's serializer. serde_json never
//! uses a struct's name, so the run lost `"PresenceUpdate"`; the
//! serializer is the one function naming all four fields. From it the hooked
//! function is that chain back: the caller naming `"op"` and `"d"`, its one
//! caller, and that one's caller, which calls it with opcode 3. Its output
//! starts with the text's `String`, as before.
//!
//! To send the presence again when a plugin's activities change, the host
//! hands Phoenix a presence command of its own through the function Phoenix
//! sends every gateway command through, the one logging `op 3 presence
//! update`: `fn(out, client: &Arc<Client>, command)`. It takes the command
//! and queues it for the gateway. The host's command has no activities and a
//! `since` of its own; when its text passes, the host puts in what Phoenix
//! last sent, then the hooks' activities. The client is the one Phoenix last
//! sent a command with, held by a weak reference.
//!
//! With several accounts signed in, each has a client and a presence of its
//! own. The host keeps each client it sees, and marks each presence Phoenix
//! sends with its client's place in the `since` field, so that its text,
//! written later on the gateway's thread, is known as that account's; the
//! text gets Phoenix's `since` back. The host's own command is marked the
//! same way and repeats that account's presence, never another's.
//!
//! What Discord then shows comes back in the gateway's `SESSIONS_REPLACE`
//! dispatch: every session of the account with its activities, and the
//! `all` session, the activities everyone else sees. The host reads it from
//! that dispatch's handler in Phoenix's registry (see `events.rs`) and logs
//! what `all` shows whenever it changes while a plugin has a hook.

use crate::{log, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Mnemonic, OpKind};
use protoncord_hook::Image;
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    sync::{
        Condvar, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// The presence's name and fields, as serde stores them.
const NAME_RUN: &[u8] = b"PresenceUpdatestatussinceactivitiesafk";
/// The presence's fields alone, as 2.0.101989 stores them, and where each
/// field's name starts in that run.
const FIELD_RUN: &[u8] = b"statussinceactivitiesafk";
const FIELD_STARTS: [usize; 4] = [0, 6, 11, 21];
/// What the gateway's send logs about a presence.
const SEND_LOG: &[u8] = b"op 3 presence update";
/// The gateway command a presence is, and its opcode.
const PRESENCE_TAG: u64 = 2;
const PRESENCE_OP: u64 = 3;
/// A command: its tag, then the presence: activities `Vec` (capacity,
/// pointer, length), `since`, `afk` and `status`.
const COMMAND_SIZE: usize = 0x60;
const SINCE: usize = 0x20;
const AFK: usize = 0x28;
const STATUS: usize = 0x29;
/// The `since` that marks a presence command with the gateway it is sent
/// on, `MARK | kind << 8 | gateway`: one of Phoenix's, whose own `since`
/// is put back in its text, or the host's own, which repeats what Phoenix
/// last sent on that gateway.
const MARK: u64 = 0x5052_4f54_4f4e_0000;
const PHOENIXS: u64 = 1;
const OWN: u64 = 2;
/// The most gateways kept, one an account signed in.
const MOST_GATEWAYS: usize = 8;
/// The longest command text the hooks are given.
const MOST_TEXT: usize = 1 << 20;
/// The most activities a presence may have once hooks answer, and the
/// longest an answer may be.
pub(crate) const MOST_ACTIVITIES: usize = 16;
pub(crate) const MOST_ANSWER: usize = protoncord_phoenix_api::MAX_PRESENCE_OUTPUT;
/// How long a refresh waits for others to come with it, and the least time
/// between two of the host's presences.
const GATHER: Duration = Duration::from_millis(500);
const SPACING: Duration = Duration::from_secs(4);

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Presence",
    sites: &["presence_command_text", "presence_gateway_send", "presence_sessions"],
    find,
    check,
    install,
};

/// Given `(account, presence json)`, a plugin's answer, if it has one.
pub(crate) type PresenceHook = Box<dyn Fn(u64, &str) -> Option<String> + Send + Sync>;

static HOOKS: RwLock<Vec<(u64, PresenceHook)>> = RwLock::new(Vec::new());
static TEXT: AtomicUsize = AtomicUsize::new(0);
static SEND: AtomicUsize = AtomicUsize::new(0);
/// The gateways Phoenix has sent commands with, one an account, and which
/// it sent with last.
static GATEWAYS: Mutex<Vec<Gateway>> = Mutex::new(Vec::new());
static LATEST: AtomicUsize = AtomicUsize::new(usize::MAX);
/// What Phoenix's last presence was, before hooks, and what was sent.
static LAST: Mutex<Last> = Mutex::new(Last { phoenix: None, sent: None });
/// The plugin generations whose changes have been logged once.
static LOGGED: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
/// Whether a refresh is wanted, and the worker sending it.
static WANTED: Mutex<bool> = Mutex::new(false);
static WAKE: Condvar = Condvar::new();
static WORKER: AtomicBool = AtomicBool::new(false);

/// A gateway client Phoenix has sent with, of which the host holds a weak
/// reference, and the presence Phoenix last sent on it. With several
/// accounts signed in, each has its own, and its own presence.
struct Gateway {
    client: usize,
    /// `since`, `afk` and `status` of Phoenix's last presence command.
    bytes: Option<(u64, u8, u8)>,
    /// That presence (`d`) as Phoenix made it.
    phoenix: Option<Map<String, Value>>,
}

/// What a `since` marks: the kind of command and its gateway.
fn marked(since: u64) -> Option<(u64, usize)> {
    let kind = (since >> 8) & 0xff;
    (since & !0xffff == MARK && (kind == PHOENIXS || kind == OWN)).then_some((kind, (since & 0xff) as usize))
}

fn mark(kind: u64, gateway: usize) -> u64 {
    MARK | kind << 8 | gateway as u64
}

struct Last {
    /// The presence (`d`) Phoenix last sent, as it made it.
    phoenix: Option<Map<String, Value>>,
    /// The presence last sent, with the hooks' changes.
    sent: Option<String>,
}

/// Sets, or with `None` removes, one plugin generation's hook, and sends the
/// presence again so the change shows. Hooks run in the order they were
/// first set.
pub(crate) fn set_hook(owner: u64, hook: Option<PresenceHook>) {
    let changed = {
        let mut hooks = HOOKS.write().unwrap_or_else(PoisonError::into_inner);
        match (hooks.iter().position(|(id, _)| *id == owner), hook) {
            (Some(at), Some(hook)) => {
                hooks[at].1 = hook;
                true
            }
            (None, Some(hook)) => {
                hooks.push((owner, hook));
                true
            }
            (Some(at), None) => {
                drop(hooks.remove(at));
                true
            }
            (None, None) => false,
        }
    };
    if changed {
        refresh();
    }
}

pub(crate) fn revoke(owner: u64) {
    set_hook(owner, None);
}

/// Whether this Phoenix build has the places presences are sent.
pub(crate) fn available() -> Result<(), String> {
    crate::tweaks::status(TWEAK.title)
}

/// Whether each place is there, by feature name.
pub(crate) fn features() -> Vec<(&'static str, Result<(), String>)> {
    vec![("presence.gateway", available())]
}

/// The presence last sent to the gateway, with the hooks' changes.
pub(crate) fn last_sent() -> Option<String> {
    LAST.lock().unwrap_or_else(PoisonError::into_inner).sent.clone()
}

// ---------------------------------------------------------------------------
// What a hook answers.

/// Reads a hook's answer: the activities to send in place of the ones it was
/// given. Keys the host does not know are ignored.
pub(crate) fn parse_answer(text: &str) -> Result<Vec<Value>, String> {
    if text.len() > MOST_ANSWER {
        return Err("the answer is too long".into());
    }
    let Value::Object(answer) = serde_json::from_str::<Value>(text).map_err(|error| error.to_string())? else {
        return Err("an answer is a JSON object".into());
    };
    let Some(activities) = answer.get("activities") else {
        return Err("the answer has no activities".into());
    };
    let Value::Array(activities) = activities else {
        return Err("activities is not a list".into());
    };
    if activities.len() > MOST_ACTIVITIES {
        return Err(format!("{} activities, more than {MOST_ACTIVITIES}", activities.len()));
    }
    for activity in activities {
        check_activity(activity)?;
    }
    Ok(activities.clone())
}

/// An activity Discord takes: an object with a name and a known type. Wrong
/// ones could make Discord close the gateway connection.
fn check_activity(activity: &Value) -> Result<(), String> {
    let Value::Object(activity) = activity else { return Err("an activity is not an object".into()) };
    let name = activity.get("name").and_then(Value::as_str).unwrap_or_default();
    if name.trim().is_empty() || name.chars().count() > 128 {
        return Err("an activity's name is missing or longer than 128 characters".into());
    }
    match activity.get("type").and_then(Value::as_u64) {
        Some(0..=6) => {}
        _ => return Err("an activity's type is not 0 to 6".into()),
    }
    for (key, value) in activity {
        let fine = match key.as_str() {
            "name" | "url" | "details" | "state" | "application_id" | "sync_id" | "session_id" | "platform"
            | "details_url" | "state_url" => value.is_string() || value.is_null(),
            "type" | "created_at" | "flags" | "status_display_type" => value.is_u64() || value.is_null(),
            "timestamps" | "assets" | "party" | "secrets" | "emoji" | "metadata" => value.is_object() || value.is_null(),
            "buttons" => value.as_array().is_some_and(|buttons| buttons.len() <= 2 && buttons.iter().all(Value::is_string)),
            "instance" => value.is_boolean(),
            _ => false,
        };
        if !fine {
            return Err(format!("an activity's {key} cannot be sent"));
        }
    }
    Ok(())
}

/// Runs the hooks on a presence; `Some` when any changed its activities.
fn run_hooks(presence: &mut Map<String, Value>) -> bool {
    let hooks = HOOKS.read().unwrap_or_else(PoisonError::into_inner);
    if hooks.is_empty() {
        return false;
    }
    let account = crate::session::account().unwrap_or(0);
    let mut changed_by = Vec::new();
    for (owner, hook) in hooks.iter() {
        let Ok(current) = serde_json::to_string(&*presence) else { break };
        let Some(answer) = hook(account, &current) else { continue };
        match parse_answer(&answer) {
            Ok(activities) => {
                presence.insert("activities".into(), Value::Array(activities));
                changed_by.push(*owner);
            }
            Err(why) => log("presence", "WARN", &format!("a plugin's answer about the presence cannot be used: {why}")),
        }
    }
    drop(hooks);
    let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
    for owner in &changed_by {
        if logged.insert(*owner) {
            log("presence", "INFO", "a plugin changed the activities the account shows; later changes are not logged");
        }
    }
    !changed_by.is_empty()
}

/// The text to send in place of a gateway command's, if it is a presence
/// the host changes.
pub(crate) fn rewrite(text: &str) -> Option<String> {
    // Most commands are not presences; this skips them without parsing.
    if !text.contains("\"activities\"") {
        return None;
    }
    let Value::Object(mut command) = serde_json::from_str::<Value>(text).ok()? else { return None };
    if command.get("op").and_then(Value::as_u64) != Some(PRESENCE_OP) {
        return None;
    }
    let Some(Value::Object(presence)) = command.get_mut("d") else { return None };
    let marked = presence.get("since").and_then(Value::as_u64).and_then(marked);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    match marked {
        // The host's own: what Phoenix last sent on its gateway, sent again.
        Some((OWN, at)) => {
            let kept = GATEWAYS.lock().unwrap_or_else(PoisonError::into_inner).get(at).and_then(|gateway| gateway.phoenix.clone());
            match kept.or_else(|| last.phoenix.clone()) {
                Some(phoenix) => *presence = phoenix,
                None => {
                    presence.insert("since".into(), Value::from(0));
                }
            }
        }
        // Phoenix's, marked with its gateway: its own `since` goes back.
        Some((_, at)) => {
            let mut gateways = GATEWAYS.lock().unwrap_or_else(PoisonError::into_inner);
            let since = gateways.get(at).and_then(|gateway| gateway.bytes).map_or(0, |(since, _, _)| since);
            presence.insert("since".into(), Value::from(since));
            if let Some(gateway) = gateways.get_mut(at) {
                gateway.phoenix = Some(presence.clone());
            }
            last.phoenix = Some(presence.clone());
        }
        None => last.phoenix = Some(presence.clone()),
    }
    drop(last);
    let probed = probe_variable().is_some();
    if let (Some(added), Some(Value::Array(activities))) = (probe(), presence.get_mut("activities")) {
        activities.extend(added);
    }
    let changed = run_hooks(presence);
    let sent = serde_json::to_string(&*presence).ok();
    if probed {
        log("presence", "INFO", &format!("the presence sent shows {}", shown(presence)));
    }
    LAST.lock().unwrap_or_else(PoisonError::into_inner).sent = sent;
    if !changed && marked.is_none() && !probed {
        return None;
    }
    serde_json::to_string(&command).ok()
}

/// `PROTONCORD_PROBE_PRESENCE`: a JSON list of activities added to each
/// presence Phoenix sends, before the hooks see it, so a check can give
/// Phoenix activities it does not have, such as Spotify's. With it, each
/// presence sent is logged by its activities' types and names.
///
/// While `probe-presence.json` is in ProtonnCord's home, its list is added
/// instead. A check writes `[]` there before its last presence, so the
/// session it leaves behind, which Discord keeps for a while after the test
/// Phoenix is ended, shows nothing of the probe's.
fn probe() -> Option<Vec<Value>> {
    let variable = probe_variable()?;
    let file = crate::home_directory().ok().and_then(|home| std::fs::read_to_string(home.join(PROBE_FILE)).ok());
    probe_list(file.as_deref().unwrap_or(variable))
}

/// The probe's file in ProtonnCord's home.
const PROBE_FILE: &str = "probe-presence.json";

fn probe_variable() -> Option<&'static str> {
    static VARIABLE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VARIABLE.get_or_init(|| std::env::var("PROTONCORD_PROBE_PRESENCE").ok()).as_deref()
}

/// The probe's activities, when the text is a list of activities that can
/// be sent.
fn probe_list(text: &str) -> Option<Vec<Value>> {
    match serde_json::from_str::<Value>(text).ok()? {
        Value::Array(activities) if activities.iter().all(|activity| check_activity(activity).is_ok()) => Some(activities),
        _ => None,
    }
}

/// A presence's activities as `type:name`, for the log.
fn shown(presence: &Map<String, Value>) -> String {
    listed(presence, "activities")
}

/// The activities under `key` as `type:name`, for the log; with the probe
/// on, as `type:name (details)` for those with details, so a check can
/// read them back.
fn listed(presence: &Map<String, Value>, key: &str) -> String {
    listed_with(presence, key, probe_variable().is_some())
}

fn listed_with(presence: &Map<String, Value>, key: &str, details: bool) -> String {
    let activities: Vec<String> = presence
        .get(key)
        .and_then(Value::as_array)
        .map(|activities| {
            activities
                .iter()
                .map(|activity| {
                    let kind = activity.get("type").and_then(Value::as_u64).unwrap_or(0);
                    let name = activity.get("name").and_then(Value::as_str).unwrap_or_default();
                    match activity.get("details").and_then(Value::as_str).filter(|_| details) {
                        Some(details) => format!("{kind}:{name} ({details})"),
                        None => format!("{kind}:{name}"),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if activities.is_empty() { "no activities".into() } else { activities.join(", ") }
}

// ---------------------------------------------------------------------------
// What Discord shows.

/// The name of the dispatch listing the account's sessions.
const SESSIONS_NAME: &str = "SESSIONS_REPLACE";
/// What Discord last said everyone sees, as `shown` writes it.
static EVERYONE_SEES: Mutex<Option<String>> = Mutex::new(None);

/// The activities everyone else sees in a `SESSIONS_REPLACE` payload: its
/// `all` session's, or its only session's. Discord keeps the account's
/// activities other than its custom status in `hidden_activities` while the
/// account does not share its activity; those are said too.
fn everyone_sees(data: &[u8]) -> Option<String> {
    let Value::Array(sessions) = serde_json::from_slice::<Value>(data).ok()? else { return None };
    let all = sessions
        .iter()
        .find(|session| session.get("session_id").and_then(Value::as_str) == Some("all"))
        .or_else(|| match &sessions[..] {
            [only] => Some(only),
            _ => None,
        })?
        .as_object()?;
    let shown = shown(all);
    match all.get("hidden_activities").and_then(Value::as_array) {
        Some(hidden) if !hidden.is_empty() => {
            Some(format!("{shown}, and keeps {} hidden by the account's activity privacy", listed(all, "hidden_activities")))
        }
        _ => Some(shown),
    }
}

/// Logs what Discord says everyone sees, when it changed, while a plugin
/// has a hook or the probe is on.
fn sessions_replaced(data: &[u8]) {
    if HOOKS.read().unwrap_or_else(PoisonError::into_inner).is_empty() && probe_variable().is_none() {
        return;
    }
    let Some(now) = everyone_sees(data) else { return };
    let mut last = EVERYONE_SEES.lock().unwrap_or_else(PoisonError::into_inner);
    if last.as_deref() != Some(now.as_str()) {
        log("presence", "INFO", &format!("Discord shows everyone the activities {now}"));
        *last = Some(now);
    }
}

// ---------------------------------------------------------------------------
// Sending the presence again.

/// Asks for the presence to be sent again soon, so hooks run on it. Several
/// asks close together send it once.
pub(crate) fn refresh() {
    if available().is_err() {
        return;
    }
    *WANTED.lock().unwrap_or_else(PoisonError::into_inner) = true;
    WAKE.notify_one();
    if !WORKER.swap(true, Ordering::AcqRel)
        && std::thread::Builder::new().name("protoncord-presence".into()).spawn(worker).is_err()
    {
        WORKER.store(false, Ordering::Release);
    }
}

fn worker() {
    let mut sent_at: Option<Instant> = None;
    loop {
        let mut wanted = WANTED.lock().unwrap_or_else(PoisonError::into_inner);
        while !*wanted {
            wanted = WAKE.wait(wanted).unwrap_or_else(PoisonError::into_inner);
        }
        drop(wanted);
        std::thread::sleep(GATHER);
        if let Some(at) = sent_at {
            std::thread::sleep(SPACING.saturating_sub(at.elapsed()));
        }
        *WANTED.lock().unwrap_or_else(PoisonError::into_inner) = false;
        // The account Phoenix used last, the one its window shows as a rule.
        match send_own(LATEST.load(Ordering::Acquire)) {
            Ok(()) => {
                log("presence", "INFO", "sent the presence again for the plugins' activities");
                sent_at = Some(Instant::now());
            }
            Err(why) => log("presence", "INFO", &format!("the presence was not sent again: {why}")),
        }
    }
}

/// Hands gateway `at` a presence command of the host's, which its text
/// makes the presence Phoenix last sent on it.
fn send_own(at: usize) -> Result<(), String> {
    let send = SEND.load(Ordering::Acquire);
    if send == 0 {
        return Err("the gateway's send is not installed".into());
    }
    let (client, bytes) = {
        let gateways = GATEWAYS.lock().unwrap_or_else(PoisonError::into_inner);
        let gateway = gateways.get(at).ok_or("Phoenix has not used its gateway yet")?;
        (gateway.client, gateway.phoenix.as_ref().and(gateway.bytes))
    };
    let Some((_, afk, status)) = bytes else {
        return Err("Phoenix has not sent a presence yet".into());
    };
    if !upgrade(client) {
        return Err("the gateway's client is gone".into());
    }
    let mut command = [0u8; COMMAND_SIZE];
    command[..8].copy_from_slice(&PRESENCE_TAG.to_le_bytes());
    // An empty `Vec`: no capacity, a dangling aligned pointer, no length.
    command[0x10..0x18].copy_from_slice(&8usize.to_le_bytes());
    command[SINCE..SINCE + 8].copy_from_slice(&mark(OWN, at).to_le_bytes());
    command[AFK] = afk;
    command[STATUS] = status;
    let mut out = [0u64; 2];
    let holder = client;

    // SAFETY: Phoenix's own send, through its trampoline: it moves the
    // command, which owns nothing, into the gateway's queue under the
    // client's lock. The client is held by the strong reference taken
    // above for the call.
    unsafe {
        let send: SendFn = std::mem::transmute(send);
        send(out.as_mut_ptr(), &raw const holder, command.as_ptr());
    }
    release(client);
    Ok(())
}

/// Sends each account's presence again as it is, for the dispatch Discord
/// answers it with, `SESSIONS_REPLACE`: the host applies its own dispatches
/// on the thread applying Discord's (see `local_messages.rs`), and only to
/// the client state of the account whose conversation it is in, so every
/// account is asked.
pub(crate) fn ask_for_dispatch() -> Result<(), String> {
    available()?;
    let gateways = GATEWAYS.lock().unwrap_or_else(PoisonError::into_inner).len();
    let mut why = "Phoenix has not used its gateway yet".to_owned();
    let mut asked = false;
    for at in 0..gateways {
        match send_own(at) {
            Ok(()) => asked = true,
            Err(not) => why = not,
        }
    }
    if asked { Ok(()) } else { Err(why) }
}

/// Whether the client whose `ArcInner` is at `inner` is still there: its
/// strong count, the first word, is not 0. The host's weak reference keeps
/// the allocation.
fn alive(inner: usize) -> bool {
    // SAFETY: as in `upgrade`.
    unsafe { &*(inner as *const AtomicUsize) }.load(Ordering::Acquire) != 0
}

/// Takes a weak reference to the `Arc` whose allocation is at `inner`, as
/// `Arc::downgrade` does.
fn downgrade(inner: usize) -> bool {
    // SAFETY: `inner` is a live `ArcInner` Phoenix just used; its weak count
    // is the second word.
    let weak = unsafe { &*((inner + 8) as *const AtomicUsize) };
    let mut count = weak.load(Ordering::Relaxed);
    loop {
        // usize::MAX: locked by `Arc::get_mut`, briefly.
        if count == usize::MAX {
            std::hint::spin_loop();
            count = weak.load(Ordering::Relaxed);
            continue;
        }
        if count > isize::MAX as usize {
            return false;
        }
        match weak.compare_exchange_weak(count, count + 1, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(now) => count = now,
        }
    }
}

/// Takes a strong reference while one is left, as `Weak::upgrade` does.
fn upgrade(inner: usize) -> bool {
    // SAFETY: the host's weak reference keeps the allocation, whose strong
    // count is the first word.
    let strong = unsafe { &*(inner as *const AtomicUsize) };
    let mut count = strong.load(Ordering::Relaxed);
    loop {
        if count == 0 || count > isize::MAX as usize {
            return false;
        }
        match strong.compare_exchange_weak(count, count + 1, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(now) => count = now,
        }
    }
}

/// Gives back the strong reference `upgrade` took. Were it the last, the
/// client would have to be dropped, which only Phoenix can do: then it is
/// kept instead.
fn release(inner: usize) {
    // SAFETY: as in `upgrade`.
    let strong = unsafe { &*(inner as *const AtomicUsize) };
    let mut count = strong.load(Ordering::Relaxed);
    while count > 1 {
        match strong.compare_exchange_weak(count, count - 1, Ordering::Release, Ordering::Relaxed) {
            Ok(_) => return,
            Err(now) => count = now,
        }
    }
}

// ---------------------------------------------------------------------------
// The sites.

type Text = unsafe extern "C" fn(*mut usize, *const u8) -> *mut usize;
type SendFn = unsafe extern "C" fn(*mut u64, *const usize, *const u8) -> *mut u64;

unsafe extern "C" fn text_detour(out: *mut usize, command: *const u8) -> *mut usize {
    // SAFETY: installed only once TEXT holds the original.
    let original: Text = unsafe { std::mem::transmute(TEXT.load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own call.
    let result = unsafe { original(out, command) };
    if out.is_null() {
        return result;
    }
    let _ = std::panic::catch_unwind(|| {
        let address = out as usize;
        let Some((_, pointer, length)) = crate::send::string_at(address) else { return };
        if length == 0 || length > MOST_TEXT {
            return;
        }
        // SAFETY: the `String` Phoenix just wrote, owned by the caller.
        let bytes = unsafe { std::slice::from_raw_parts(pointer as *const u8, length) };
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        // A test may keep the account out of voice (see `test_account.rs`).
        let held = crate::test_account::held_back(text);
        let voice = held.is_some();
        if let Some(changed) = held.or_else(|| rewrite(text))
            && !crate::send::replace(address, &changed)
        {
            let what = if voice { "a voice state update could not be held back" } else { "the changed presence could not be put in place" };
            log("presence", if voice { "ERROR" } else { "WARN" }, what);
        }
    });
    result
}

unsafe extern "C" fn send_detour(out: *mut u64, client: *const usize, command: *const u8) -> *mut u64 {
    // SAFETY: installed only once SEND holds the original.
    let original: SendFn = unsafe { std::mem::transmute(SEND.load(Ordering::Acquire)) };
    let _ = std::panic::catch_unwind(|| {
        if client.is_null() || command.is_null() {
            return;
        }
        // SAFETY: Phoenix's own reference to its client, and the command it
        // is about to send, both live for this call.
        let (inner, tag) = unsafe { (*client, (command as *const u64).read_unaligned()) };
        if inner == 0 {
            return;
        }
        let mut gateways = GATEWAYS.lock().unwrap_or_else(PoisonError::into_inner);
        let known = gateways.iter().position(|gateway| gateway.client == inner);
        let at = match known {
            Some(at) => at,
            None => {
                if !downgrade(inner) {
                    return;
                }
                // A client gone, as after a reconnection, gives its place to
                // the new one. Its weak reference is kept: its memory stays,
                // never the client.
                let fresh = Gateway { client: inner, bytes: None, phoenix: None };
                if gateways.len() < MOST_GATEWAYS {
                    gateways.push(fresh);
                    gateways.len() - 1
                } else {
                    let Some(gone) = gateways.iter().position(|gateway| !alive(gateway.client)) else { return };
                    gateways[gone] = fresh;
                    gone
                }
            }
        };
        if tag == PRESENCE_TAG {
            // SAFETY: a presence command is COMMAND_SIZE bytes, Phoenix's to
            // send: its `since` is marked with the gateway, for its text to
            // be known as this account's, and put back in the text.
            unsafe {
                let since_at = command.add(SINCE) as *mut u64;
                let since = since_at.read_unaligned();
                if marked(since).is_none() {
                    gateways[at].bytes = Some((since, *command.add(AFK), *command.add(STATUS)));
                    since_at.write_unaligned(mark(PHOENIXS, at));
                }
            }
        }
        let before = LATEST.swap(at, Ordering::AcqRel);
        drop(gateways);
        // A new gateway gets the plugins' activities.
        if known.is_none() && before != usize::MAX && !HOOKS.read().unwrap_or_else(PoisonError::into_inner).is_empty() {
            refresh();
        }
    });
    // SAFETY: Phoenix's own call.
    unsafe { original(out, client, command) }
}

static SESSIONS: AtomicUsize = AtomicUsize::new(0);

/// What a dispatch handler is given: the event's name and its payload.
#[repr(C)]
struct Dispatch {
    name: *const u8,
    name_len: usize,
    data: *const u8,
    data_len: usize,
}

/// Hands the dispatch to `sessions_before`, then runs the handler with every
/// register and stack argument as it was given.
#[unsafe(naked)]
unsafe extern "C" fn sessions_stub() {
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
        "jmp qword ptr [rip + {original}]",
        before = sym sessions_before,
        original = sym SESSIONS,
    )
}

/// Called on the thread applying `SESSIONS_REPLACE`, before its handler.
unsafe extern "C" fn sessions_before(_out: *mut u8, store: *const u8, dispatch: *const Dispatch, effects: *mut std::ffi::c_void) {
    // SAFETY: the store and effects Phoenix gives this dispatch's handler,
    // on the thread applying it, before the handler has started.
    unsafe { crate::local_messages::apply(store as usize, effects) };
    let _ = std::panic::catch_unwind(|| {
        if dispatch.is_null() {
            return;
        }
        // SAFETY: Phoenix lends the dispatch and its data for the handler's
        // call, which has not started yet.
        let data = unsafe {
            let dispatch = &*dispatch;
            if dispatch.data.is_null() || dispatch.data_len > MOST_TEXT {
                return;
            }
            std::slice::from_raw_parts(dispatch.data, dispatch.data_len)
        };
        sessions_replaced(data);
    });
}

fn starts_of(image: &Image, sites: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
    sites.into_iter().filter_map(|site| image.function(site)).map(|(start, _)| start).collect()
}

fn callers(image: &Image, target: usize) -> BTreeSet<usize> {
    starts_of(image, image.call_references(&[target]).into_iter().map(|(_, site)| site))
}

fn only(found: BTreeSet<usize>, what: &str) -> Result<usize, String> {
    match found.into_iter().collect::<Vec<_>>()[..] {
        [one] => Ok(one),
        ref many => Err(format!("found {} {what}, not 1", many.len())),
    }
}

/// Whether the function writes `"op"` and `"d"` as map keys: the two-byte
/// and one-byte stores of their text into fresh strings.
fn writes_op_and_d(image: &Image, function: usize) -> bool {
    let Some(body) = crate::code::function(image, function) else { return false };
    let stores = |code: Code, value: u64| {
        body.iter().any(|instruction| {
            instruction.code() == code
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_displacement64() == 0
                && instruction.immediate(1) == value
        })
    };
    stores(Code::Mov_rm16_imm16, u64::from(u16::from_le_bytes(*b"op"))) && stores(Code::Mov_rm8_imm8, u64::from(b'd'))
}

/// Whether the function passes `text` as a `&str` (its address, then its
/// length) to a call.
fn passes_str(image: &Image, body: &[iced_x86::Instruction], text: &[u8]) -> bool {
    crate::code::calls(body).iter().any(|call| {
        call.args.windows(2).any(|pair| match (pair[0], pair[1]) {
            (crate::code::Value::Static(at), crate::code::Value::Immediate(length)) => {
                length == text.len() as u64 && image.read(at, text.len()) == Some(text)
            }
            _ => false,
        })
    })
}

/// Whether the function writes `{"op":..,"d":..}` as JSON text (2.0.101989
/// on): it names `"op"` and `"d"` to the serializer's calls.
fn names_op_and_d(image: &Image, function: usize) -> bool {
    crate::code::function(image, function).is_some_and(|body| passes_str(image, &body, b"op") && passes_str(image, &body, b"d"))
}

/// Whether the function matches commands to their writers (2.0.101989 on):
/// one of its calls is given the presence's opcode (in `dl`) and calls a
/// function writing `{"op":..,"d":..}`.
fn dispatches_presence(image: &Image, function: usize) -> bool {
    let Some(body) = crate::code::function(image, function) else { return false };
    crate::code::calls(&body).iter().any(|call| {
        call.args[1] == crate::code::Value::Immediate(PRESENCE_OP)
            && crate::code::call_targets(image, call.target)
                .is_some_and(|targets| targets.into_iter().any(|target| names_op_and_d(image, target)))
    })
}

/// The presence's serializer: the one function loading the run of its name
/// and fields, or since 2.0.101989 (which has no name in the run) the one
/// naming all four fields.
fn find_serializer(image: &Image) -> Result<usize, String> {
    let named = starts_of(image, image.lea_references(&image.find_data(NAME_RUN)).into_iter().map(|(_, site)| site));
    if !named.is_empty() {
        return only(named, "functions naming the presence's fields");
    }
    let runs = image.find_data(FIELD_RUN);
    let fields = starts_of(image, image.lea_references(&runs).into_iter().map(|(_, site)| site))
        .into_iter()
        .filter(|&function| {
            let Some(loads) = crate::code::function_loads(image, function) else { return false };
            let loaded: BTreeSet<usize> = loads.into_iter().map(|(_, target)| target).collect();
            runs.iter().any(|&run| FIELD_STARTS.iter().all(|&start| loaded.contains(&(run + start))))
        })
        .collect();
    only(fields, "functions naming the presence's fields")
}

/// The function that writes a gateway command as text.
fn find_text(image: &Image) -> Result<usize, String> {
    let serializer = find_serializer(image)?;
    // The presence is also part of the IDENTIFY command, whose builder has
    // callers of its own; the function turning any command into a value
    // has one, the function writing it as text. Since 2.0.101989 the
    // serializer's caller writes `{"op":..,"d":..}` itself, for one writer
    // of presences, which the function writing every command calls.
    let mut found = BTreeSet::new();
    for valuer in callers(image, serializer) {
        let Ok(caller) = only(callers(image, valuer), "callers") else { continue };
        if writes_op_and_d(image, caller) {
            found.insert(caller);
        } else if names_op_and_d(image, valuer)
            && let Ok(text) = only(callers(image, caller), "callers")
            && dispatches_presence(image, text)
        {
            found.insert(text);
        }
    }
    only(found, "functions writing gateway commands as text")
}

/// Whether `send` first asks whether its third argument is a presence: it
/// compares the command's tag with the presence's, in memory (`cmp [r8],
/// 2`) or, since 2.0.101989, loaded first (`mov rax, [r8]; cmp rax, 2`).
fn is_send(image: &Image, send: usize) -> bool {
    let Some(body) = crate::code::function(image, send) else { return false };
    let from_command = |instruction: &iced_x86::Instruction| {
        instruction.memory_base() == iced_x86::Register::R8
            && instruction.memory_index() == iced_x86::Register::None
            && instruction.memory_displacement64() == 0
    };
    let mut tag = None;
    body.iter().take(16).any(|instruction| {
        if instruction.code() == Code::Mov_r64_rm64 && instruction.op1_kind() == OpKind::Memory && from_command(instruction) {
            tag = Some(instruction.op0_register());
            return false;
        }
        let compared = match instruction.op0_kind() {
            OpKind::Memory => from_command(instruction),
            OpKind::Register => tag == Some(instruction.op0_register()),
            _ => false,
        };
        instruction.mnemonic() == Mnemonic::Cmp
            && compared
            && matches!(instruction.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate8to64 | OpKind::Immediate32 | OpKind::Immediate8)
            && instruction.immediate(1) == PRESENCE_TAG
    }) && crate::code::loads_text(image, send, SEND_LOG).is_some()
}

fn find_send(image: &Image) -> Result<usize, String> {
    let logs = image.find_data(SEND_LOG);
    let send = only(starts_of(image, image.lea_references(&logs).into_iter().map(|(_, site)| site)), "gateway sends")?;
    is_send(image, send).then_some(send).ok_or_else(|| "the gateway's send changed".into())
}

fn find(image: &Image) -> Vec<Site> {
    let mut sites = vec![find_text(image), find_send(image)];
    sites.extend(crate::events::locate(image, &[SESSIONS_NAME]));
    sites
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let [text, send, sessions] = sites[..] else { return Err("presence has 3 sites".into()) };
    if image.function(text).map(|(start, _)| start) != Some(text)
        || !(writes_op_and_d(image, text) || dispatches_presence(image, text))
    {
        return Err("the function writing gateway commands changed".into());
    }
    if !is_send(image, send) {
        return Err("the gateway's send changed".into());
    }
    if image.function(sessions).map(|(start, _)| start) != Some(sessions) {
        return Err(format!("the {SESSIONS_NAME} handler changed"));
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the functions; each
    // detour has its function's signature and passes every argument on.
    unsafe {
        let text = protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(text_detour, 2))?;
        TEXT.store(text, Ordering::Release);
        let send = protoncord_hook::hook(image, sites[1], protoncord_hook::detour!(send_detour, 3))?;
        SEND.store(send, Ordering::Release);
        // The stub keeps every register and stack argument for the handler.
        let sessions = protoncord_hook::hook(image, sites[2], sessions_stub as *const () as usize)?;
        SESSIONS.store(sessions, Ordering::Release);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_activities_that_can_be_sent() {
        let one = r#"{"activities": [{"name": "Chess", "type": 0, "details": "Winning", "timestamps": {"start": 1}}], "later": 1}"#;
        assert_eq!(parse_answer(one).unwrap().len(), 1);
        assert!(parse_answer(r#"{"activities": []}"#).unwrap().is_empty());
        assert!(parse_answer("{}").is_err());
        assert!(parse_answer("[]").is_err());
        assert!(parse_answer(r#"{"activities": [{"type": 0}]}"#).is_err());
        assert!(parse_answer(r#"{"activities": [{"name": "x", "type": 9}]}"#).is_err());
        assert!(parse_answer(r#"{"activities": [{"name": "x", "type": 0, "evil": 1}]}"#).is_err());
        assert!(parse_answer(r#"{"activities": [{"name": "x", "type": 0, "buttons": ["a", "b", "c"]}]}"#).is_err());
        let many = format!(r#"{{"activities": [{}]}}"#, vec![r#"{"name":"x","type":0}"#; MOST_ACTIVITIES + 1].join(","));
        assert!(parse_answer(&many).is_err());
    }

    #[test]
    fn commands_that_are_not_presences_pass() {
        assert_eq!(rewrite(r#"{"d":{"guild_id":"1"},"op":4}"#), None);
        assert_eq!(rewrite(r#"{"d":{"activities":[]},"op":4}"#), None);
        assert_eq!(rewrite("not json \"activities\""), None);
    }

    #[test]
    fn hooks_change_a_presence_and_own_presences_repeat_phoenixs() {
        set_hook(
            900,
            Some(Box::new(|_, json| {
                let presence: Value = serde_json::from_str(json).unwrap();
                let mut activities = presence["activities"].as_array().cloned().unwrap_or_default();
                activities.push(serde_json::json!({"name": "Added", "type": 0}));
                Some(serde_json::json!({ "activities": activities }).to_string())
            })),
        );
        let phoenix = r#"{"d":{"activities":[{"name":"Custom Status","type":4,"state":"hi"}],"afk":false,"since":0,"status":"online"},"op":3}"#;
        let changed: Value = serde_json::from_str(&rewrite(phoenix).unwrap()).unwrap();
        assert_eq!(changed["op"], 3);
        assert_eq!(changed["d"]["status"], "online");
        assert_eq!(changed["d"]["activities"][1]["name"], "Added");
        assert_eq!(changed["d"]["activities"][0]["state"], "hi");
        // The host's own presence carries what Phoenix sent last, on a
        // gateway it knows nothing of.
        let own = |at: usize| format!(r#"{{"d":{{"activities":[],"afk":false,"since":{},"status":"online"}},"op":3}}"#, mark(OWN, at));
        let again: Value = serde_json::from_str(&rewrite(&own(MOST_GATEWAYS)).unwrap()).unwrap();
        assert_eq!(again["d"]["since"], 0);
        assert_eq!(again["d"]["activities"].as_array().unwrap().len(), 2);
        assert!(last_sent().unwrap().contains("Added"));
        set_hook(900, None);
        let back: Value = serde_json::from_str(&rewrite(&own(MOST_GATEWAYS)).unwrap()).unwrap();
        assert_eq!(back["d"]["activities"].as_array().unwrap().len(), 1);

        // With two accounts, each gateway has its own presence: Phoenix's are
        // marked with theirs as they are sent, and get their `since` back.
        {
            let mut gateways = GATEWAYS.lock().unwrap();
            gateways.clear();
            gateways.push(Gateway { client: 1, bytes: Some((0, 0, 1)), phoenix: None });
            gateways.push(Gateway { client: 2, bytes: Some((1234, 1, 2)), phoenix: None });
        }
        let first = format!(r#"{{"d":{{"activities":[],"afk":false,"since":{},"status":"dnd"}},"op":3}}"#, mark(PHOENIXS, 0));
        let second = format!(
            r#"{{"d":{{"activities":[{{"name":"Custom Status","type":4,"state":"alt"}}],"afk":true,"since":{},"status":"idle"}},"op":3}}"#,
            mark(PHOENIXS, 1)
        );
        let first: Value = serde_json::from_str(&rewrite(&first).unwrap()).unwrap();
        let second: Value = serde_json::from_str(&rewrite(&second).unwrap()).unwrap();
        assert_eq!((first["d"]["since"].as_u64(), second["d"]["since"].as_u64()), (Some(0), Some(1234)));
        // The host's own on each repeats that gateway's, not the last sent.
        let first: Value = serde_json::from_str(&rewrite(&own(0)).unwrap()).unwrap();
        let second: Value = serde_json::from_str(&rewrite(&own(1)).unwrap()).unwrap();
        assert_eq!((first["d"]["status"].as_str(), first["d"]["since"].as_u64()), (Some("dnd"), Some(0)));
        assert_eq!((second["d"]["status"].as_str(), second["d"]["activities"][0]["state"].as_str()), (Some("idle"), Some("alt")));
        GATEWAYS.lock().unwrap().clear();
    }

    #[test]
    fn only_the_hosts_marks_are_marks() {
        assert_eq!(marked(mark(PHOENIXS, 3)), Some((PHOENIXS, 3)));
        assert_eq!(marked(mark(OWN, 0)), Some((OWN, 0)));
        assert_eq!(marked(0), None);
        assert_eq!(marked(1_797_661_084_480), None, "a time Phoenix went idle");
        assert_eq!(marked(MARK | 7 << 8), None);
    }

    #[test]
    fn everyone_sees_the_all_session() {
        let sessions = br#"[
            {"session_id":"a1","status":"online","activities":[{"name":"Mine","type":0}]},
            {"session_id":"all","status":"online","activities":[{"name":"Custom Status","type":4},{"name":"Mine","type":0}]}
        ]"#;
        assert_eq!(everyone_sees(sessions).as_deref(), Some("4:Custom Status, 0:Mine"));
        let hidden = br#"[{"session_id":"all","activities":[{"name":"Custom Status","type":4}],"hidden_activities":[{"name":"Mine","type":0}]}]"#;
        assert_eq!(
            everyone_sees(hidden).as_deref(),
            Some("4:Custom Status, and keeps 0:Mine hidden by the account's activity privacy")
        );
        let one = br#"[{"session_id":"a1","status":"online","activities":[]}]"#;
        assert_eq!(everyone_sees(one).as_deref(), Some("no activities"));
        assert_eq!(everyone_sees(br#"[{"session_id":"a1"},{"session_id":"b2"}]"#), None);
        assert_eq!(everyone_sees(b"{}"), None);
    }

    #[test]
    fn the_probe_takes_only_activities_that_can_be_sent() {
        assert_eq!(probe_list("[]"), Some(Vec::new()));
        assert_eq!(probe_list(r#"[{"name":"Probe Game","type":0}]"#).map(|list| list.len()), Some(1));
        assert_eq!(probe_list(r#"[{"name":"","type":0}]"#), None);
        assert_eq!(probe_list("not json"), None);
    }

    #[test]
    fn details_are_listed_only_for_the_probe() {
        let Value::Object(presence) = serde_json::json!({"activities": [
            {"name": "Custom Status", "type": 4, "state": "hi"},
            {"name": "Stats", "type": 0, "details": "Messages sent today: 1"}
        ]}) else {
            unreachable!()
        };
        assert_eq!(listed_with(&presence, "activities", false), "4:Custom Status, 0:Stats");
        assert_eq!(listed_with(&presence, "activities", true), "4:Custom Status, 0:Stats (Messages sent today: 1)");
    }

    #[test]
    #[ignore = "reads two whole Phoenix builds; run with --ignored"]
    fn finds_the_gateway_in_every_windows_build() {
        let mut paths: Vec<std::path::PathBuf> =
            protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").map(|(_, path)| path).collect();
        paths.extend(protoncord_hook::location::installed());
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let _ = image.index_calls();
            let sites: Vec<usize> = find(&image)
                .into_iter()
                .collect::<Result<_, _>>()
                .unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            check(&image, &sites).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            eprintln!(
                "{}: writes commands at {:#x}, sends at {:#x}, reads sessions at {:#x}",
                path.display(),
                sites[0] - image.base(),
                sites[1] - image.base(),
                sites[2] - image.base()
            );
        }
    }
}
