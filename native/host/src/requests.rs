//! Rules plugins set through `protoncord.requests` for the requests Discord
//! itself makes to its API: empty the lists a request carries, or send it
//! nowhere.
//!
//! The rules are applied by the transport gate (`send.rs`) to the request
//! description, before Phoenix builds the HTTP request from it, so what
//! leaves is what the rules left. Nothing is written but a buffer found by
//! its content: the request's JSON body, or its route.

use crate::log;
use protoncord_hook::memory;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    sync::{
        Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READWRITE, VirtualQuery,
};

/// Keep the request, with every list at the top of its JSON body emptied.
pub(crate) const EMPTY: u32 = protoncord_phoenix_api::REQUEST_EMPTY;
/// Send the request to a path Discord does not serve, with its body blanked.
pub(crate) const STOP: u32 = protoncord_phoenix_api::REQUEST_STOP;
const MAX_ROUTE: usize = 256;

/// Where Phoenix's request description keeps a body (pointer, length), in
/// build 678271; any other (pointer, length) in the description whose bytes
/// are a JSON object is taken when this one is not.
const BODY: usize = 0x170;
/// The description's size, as far as it is searched.
const DESCRIPTION: usize = 0x240;
/// What a stopped request is sent to instead.
const NOWHERE: &[u8] = b"/protoncord-stopped";
const MAX_BODY: usize = 64 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    segments: Vec<String>,
    action: u32,
}

impl Rule {
    /// A route such as `/science` or `/channels/*/typing`: `*` stands for
    /// any one segment, and the whole path must match. Queries are ignored.
    pub(crate) fn new(route: &str, action: u32) -> Option<Self> {
        if !matches!(action, EMPTY | STOP) || route.len() > MAX_ROUTE || !route.starts_with('/') {
            return None;
        }
        let segments: Vec<String> = route[1..].split('/').map(str::to_owned).collect();
        segments
            .iter()
            .all(|segment| {
                !segment.is_empty()
                    && (segment == "*" || segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_@.".contains(&byte)))
            })
            .then_some(Self { segments, action })
    }

    fn matches(&self, path: &str) -> bool {
        let path = path.split('?').next().unwrap_or_default();
        let Some(path) = path.strip_prefix('/') else { return false };
        let parts: Vec<&str> = path.split('/').collect();
        parts.len() == self.segments.len()
            && self.segments.iter().zip(&parts).all(|(segment, part)| segment == "*" || segment == part)
    }
}

static RULES: RwLock<BTreeMap<u64, Vec<Rule>>> = RwLock::new(BTreeMap::new());
static ANY: AtomicBool = AtomicBool::new(false);
/// (owner, route, action) already logged, so each is logged once.
static LOGGED: Mutex<BTreeSet<(u64, String, u32)>> = Mutex::new(BTreeSet::new());

/// Replaces one plugin generation's rules.
pub(crate) fn set(owner: u64, rules: Vec<Rule>) {
    let mut all = RULES.write().unwrap_or_else(PoisonError::into_inner);
    if rules.is_empty() {
        all.remove(&owner);
    } else {
        all.insert(owner, rules);
    }
    ANY.store(!all.is_empty(), Ordering::Release);
}

pub(crate) fn revoke(owner: u64) {
    set(owner, Vec::new());
}

/// What the rules want done with a request to `paths`, and for whom: the
/// strongest action any rule asks for.
fn decide(paths: &[String]) -> Option<(u32, u64, String)> {
    let all = RULES.read().unwrap_or_else(PoisonError::into_inner);
    let mut decided: Option<(u32, u64, String)> = None;
    for (&owner, rules) in all.iter() {
        for rule in rules {
            if let Some(path) = paths.iter().find(|path| rule.matches(path))
                && decided.as_ref().is_none_or(|(action, ..)| rule.action == STOP && *action != STOP)
            {
                decided = Some((rule.action, owner, path.split('?').next().unwrap_or_default().to_owned()));
            }
        }
    }
    decided
}

/// What is left to do once Phoenix has built a request: its body, when the
/// description held none to change.
pub(crate) struct After {
    action: u32,
    owner: u64,
    path: String,
}

/// The transport gate's call, with the description of a request about to
/// be built. Its route and, where the description holds it, its JSON body
/// are changed here; otherwise the body is changed in [`after`].
pub(crate) fn apply(request: usize) -> Option<After> {
    let watching = crate::notifications::active();
    if !ANY.load(Ordering::Acquire) && !watching {
        return None;
    }
    let paths = crate::send::request_paths(request);
    // A read receipt Phoenix sends lets the conversation ping again.
    if watching && let Some(channel) = paths.iter().find_map(|path| crate::notifications::acked(path)) {
        crate::notifications::read(channel);
    }
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    let (action, owner, path) = decide(&paths)?;
    let mut route = Ok(());
    if action == STOP {
        let ours: Vec<&str> = paths.iter().map(String::as_str).chain([path.as_str()]).collect();
        route = stop_route(request, &path, &ours);
    }
    let body = match body(request) {
        Some((pointer, length)) => change(pointer, length, action).map(Some),
        None => Ok(None),
    };
    let done = route.and(body);
    match done {
        Ok(Some(what)) => {
            report(owner, &path, action, Ok(what));
            None
        }
        Ok(None) => Some(After { action, owner, path }),
        Err(why) => {
            report(owner, &path, action, Err(why));
            None
        }
    }
}

/// The transport gate's call once Phoenix has built the request: the body
/// it built, when there is exactly one JSON object within reach of `out`.
pub(crate) fn after(out: usize, after: After) {
    let done = match built_body(out) {
        Some((pointer, length)) => change(pointer, length, after.action),
        None => Ok(if after.action == STOP { "stopped" } else { "found no body in" }),
    };
    report(after.owner, &after.path, after.action, done);
}

fn report(owner: u64, path: &str, action: u32, done: Result<&'static str, String>) {
    let first = LOGGED.lock().unwrap_or_else(PoisonError::into_inner).insert((owner, path.to_owned(), action));
    match done {
        Ok(what) if first => log("requests", "INFO", &format!("{what} a request to {path}, as a plugin asked; later ones are not logged")),
        Ok(_) => {}
        Err(why) => log("requests", "WARN", &format!("cannot change a request to {path}: {why}")),
    }
}

/// Empties the lists of the JSON body at `pointer`, or blanks it for a
/// stopped request.
fn change(pointer: usize, length: usize, action: u32) -> Result<&'static str, String> {
    if action == STOP {
        write(pointer, &vec![b' '; length])?;
        return Ok("stopped");
    }
    let bytes = memory::read(pointer, length).ok_or("its body cannot be read")?;
    let Some(new) = emptied(&bytes) else { return Ok("found nothing to empty in") };
    write(pointer, &new)?;
    Ok("emptied the lists of")
}

/// Every list at the top of the JSON object `body` emptied, padded with
/// spaces to its length. `None` if it is not an object or nothing changes.
pub(crate) fn emptied(body: &[u8]) -> Option<Vec<u8>> {
    let mut value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let fields = value.as_object_mut()?;
    let mut changed = false;
    for field in fields.values_mut() {
        if let serde_json::Value::Array(list) = field
            && !list.is_empty()
        {
            list.clear();
            changed = true;
        }
    }
    let mut text = serde_json::to_vec(&value).ok()?;
    (changed && text.len() <= body.len()).then(|| {
        text.resize(body.len(), b' ');
        text
    })
}

/// Points the request at a path Discord does not serve.
/// Sends the request nowhere. Phoenix keeps the route in several places
/// before it builds a request, among them a whole URL; every buffer within
/// two pointers of the executor's future or the description that holds the
/// route, alone or at the end of a Discord API URL, has the route's bytes
/// replaced by [`nowhere`] of the same length, so no length changes.
///
/// A word followed there may be stale, pointing at a freed block that holds
/// the route still or again; only such text is ever written, and the host's
/// own copies of the route (`ours`), which can sit in a reused block, are
/// left alone.
pub(crate) fn stop_route(request: usize, path: &str, ours: &[&str]) -> Result<(), String> {
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let roots = [(crate::send::polling_future(), FUTURE), (request, DESCRIPTION)];
    for (root, size) in roots {
        if root != 0 {
            route_copies(root, size, 2, path.as_bytes(), &mut seen, &mut found);
        }
    }
    if found.is_empty() {
        return Err("its route cannot be found".into());
    }
    let own = |at: usize| ours.iter().any(|text| (text.as_ptr() as usize..text.as_ptr() as usize + text.len()).contains(&at));
    found.retain(|&at| !own(at));
    if found.is_empty() {
        return Err("its route cannot be found".into());
    }
    for at in found {
        write(at, &nowhere(path.len()))?;
    }
    Ok(())
}

/// How much of the executor's future is searched for the route.
const FUTURE: usize = 0x400;

/// Where, within `depth` pointers of `address`, a buffer holds `path`:
/// the address of the route's first byte in each.
fn route_copies(address: usize, size: usize, depth: u32, path: &[u8], seen: &mut BTreeSet<usize>, found: &mut BTreeSet<usize>) {
    if !seen.insert(address) || seen.len() > 2048 {
        return;
    }
    let Some(bytes) = memory::read(address, size) else { return };
    let word = |at: usize| usize::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    for at in (0..size - 8).step_by(8) {
        let (pointer, length) = (word(at), word(at + 8));
        if pointer < 0x10000 || pointer >> 47 != 0 {
            continue;
        }
        if (path.len()..=MAX_URL).contains(&length)
            && let Some(text) = memory::read(pointer, length)
            && let Some(offset) = route_in(&text, path)
        {
            found.insert(pointer + offset);
        } else if depth > 0 {
            route_copies(pointer, 0x100, depth - 1, path, seen, found);
        }
    }
}

/// The longest URL searched for a route.
const MAX_URL: usize = 4096;

/// Where `path` is the route in `text`: the whole of it, or the path of a
/// Discord API URL (`https://…/api/v9/…`), either with a query after it.
fn route_in(text: &[u8], path: &[u8]) -> Option<usize> {
    let ends = |at: usize| matches!(text.get(at + path.len()), None | Some(b'?'));
    if text.starts_with(path) && ends(0) {
        return Some(0);
    }
    let rest = text.strip_prefix(b"https://")?;
    let host = rest.iter().position(|&byte| byte == b'/')?;
    let after_host = &rest[host..];
    let api = after_host.strip_prefix(b"/api/v")?;
    let version = api.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let at = 8 + host + 6 + version;
    (version > 0 && text[at..].starts_with(path) && ends(at)).then_some(at)
}

/// A path of `length` bytes that Discord does not serve.
fn nowhere(length: usize) -> Vec<u8> {
    let mut path: Vec<u8> = NOWHERE.iter().copied().take(length).collect();
    path.resize(length, b'_');
    path
}

/// The JSON body Phoenix built: the one buffer within three pointers of the
/// built request (past its first word, the HTTP client) whose bytes are a
/// JSON object. Two or more and none is taken.
fn built_body(out: usize) -> Option<(usize, usize)> {
    fn search(address: usize, depth: u32, seen: &mut BTreeSet<usize>, found: &mut BTreeSet<(usize, usize)>) {
        if !seen.insert(address) || seen.len() > 4096 {
            return;
        }
        let Some(bytes) = memory::read(address, 0x100) else { return };
        let word = |i: usize| usize::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        for offset in (0..0x100 - 16).step_by(8) {
            let (pointer, length) = (word(offset), word(offset + 8));
            if pointer < 0x10000 || pointer >> 47 != 0 {
                continue;
            }
            if is_json_object(pointer, length) {
                found.insert((pointer, length));
            } else if depth > 0 {
                search(pointer, depth - 1, seen, found);
            }
        }
    }
    let mut found = BTreeSet::new();
    search(out + 8, 3, &mut BTreeSet::new(), &mut found);
    let mut found = found.into_iter();
    match (found.next(), found.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

/// The request's JSON body: at `BODY`, or else any (pointer, length) pair in
/// the description whose bytes are a JSON object.
pub(crate) fn body(request: usize) -> Option<(usize, usize)> {
    let words = memory::read(request, DESCRIPTION)?;
    let word = |at: usize| usize::from_le_bytes(words[at..at + 8].try_into().unwrap());
    std::iter::once(BODY)
        .chain((0..DESCRIPTION - 8).step_by(8).filter(|&at| at != BODY))
        .map(|at| (word(at), word(at + 8)))
        .find(|&(pointer, length)| is_json_object(pointer, length))
}

fn is_json_object(pointer: usize, length: usize) -> bool {
    pointer >= 0x10000
        && pointer >> 47 == 0
        && (2..=MAX_BODY).contains(&length)
        && memory::read(pointer, 1).is_some_and(|first| first[0] == b'{')
        && memory::read(pointer, length)
            .is_some_and(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).is_ok_and(|value| value.is_object()))
}

/// Writes `bytes` at `pointer` if all of it is committed, writable private
/// memory: a heap buffer, never code or read-only data.
pub(crate) fn write_heap(pointer: usize, bytes: &[u8]) -> Result<(), String> {
    write(pointer, bytes)
}

fn write(pointer: usize, bytes: &[u8]) -> Result<(), String> {
    let mut at = pointer;
    let end = pointer + bytes.len();
    while at < end {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries only; `info` is a valid output.
        if unsafe { VirtualQuery(at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return Err("its memory cannot be queried".into());
        }
        if info.State != MEM_COMMIT || info.Protect & PAGE_READWRITE == 0 || info.Protect & PAGE_GUARD != 0 {
            return Err("its memory is not writable".into());
        }
        at = info.BaseAddress as usize + info.RegionSize;
    }
    // SAFETY: the whole range is committed read-write memory, and it is the
    // request's own buffer, rewritten at its own length.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer as *mut u8, bytes.len()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_are_found_alone_or_at_the_end_of_an_api_url() {
        let path = b"/channels/1/typing";
        assert_eq!(route_in(b"/channels/1/typing", path), Some(0));
        assert_eq!(route_in(b"/channels/1/typing?x=1", path), Some(0));
        assert_eq!(route_in(b"https://discord.com/api/v9/channels/1/typing", path), Some(26));
        assert_eq!(route_in(b"https://discord.com/api/v10/channels/1/typing?a", path), Some(27));
        assert_eq!(route_in(b"/channels/1/typing/more", path), None);
        assert_eq!(route_in(b"https://discord.com/channels/1/typing", path), None);
        assert_eq!(route_in(b"https://discord.com/api/v9/channels/1/typingx", path), None);
    }

    #[test]
    fn a_stopped_route_keeps_its_length() {
        assert_eq!(nowhere(35), b"/protoncord-stopped________________");
        assert_eq!(nowhere(8), b"/protonc");
    }

    #[test]
    fn routes_match_whole_paths_with_wildcard_segments() {
        let typing = Rule::new("/channels/*/typing", STOP).unwrap();
        assert!(typing.matches("/channels/123/typing"));
        assert!(!typing.matches("/channels/123/messages"));
        assert!(!typing.matches("/channels/123/typing/more"));
        let science = Rule::new("/science", EMPTY).unwrap();
        assert!(science.matches("/science"));
        assert!(science.matches("/science?x=1"));
        assert!(!science.matches("/sciencefiction"));
        for bad in ["science", "/a//b", "/a/b c", "", "/"] {
            assert_eq!(Rule::new(bad, EMPTY), None, "{bad:?}");
        }
        assert_eq!(Rule::new("/science", 7), None);
    }

    #[test]
    fn emptying_keeps_the_length_and_everything_but_lists() {
        let body = br#"{"token":"abc","events":[{"type":"x","properties":{"a":1}}]}"#;
        let new = emptied(body).unwrap();
        assert_eq!(new.len(), body.len());
        let value: serde_json::Value = serde_json::from_slice(&new).unwrap();
        assert_eq!(value, serde_json::json!({"token": "abc", "events": []}));
        assert_eq!(emptied(br#"{"events":[]}"#), None);
        assert_eq!(emptied(b"[1,2]"), None);
    }

    #[test]
    fn a_stop_outranks_an_empty_whoever_asked_first() {
        set(1, vec![Rule::new("/channels/*/typing", EMPTY).unwrap()]);
        set(2, vec![Rule::new("/channels/*/typing", STOP).unwrap()]);
        let paths = vec!["/channels/5/typing".to_owned()];
        assert_eq!(decide(&paths).map(|(action, owner, _)| (action, owner)), Some((STOP, 2)));
        revoke(2);
        assert_eq!(decide(&paths).map(|(action, owner, _)| (action, owner)), Some((EMPTY, 1)));
        revoke(1);
        assert_eq!(decide(&paths), None);
        assert!(!ANY.load(Ordering::Acquire));
    }
}
