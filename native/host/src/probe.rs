//! Development probes for learning and checking Phoenix's send path.
//! Inactive unless an environment variable enables one. They observe through
//! the send gates' observer callbacks rather than hooking anything.
//!
//! - `PROTONCORD_PROBE_SEND`: watches for a message whose text is
//!   [`MARKER`], logs how it is built and whether its text survived the
//!   gates, and ends the process before the request can be sent. Typing
//!   indicators are disarmed (sent to a path that does not exist) so nothing
//!   shows in the open conversation.
//!
//! The REST builder's client argument holds the account's token: it is never
//! read here.

use crate::{log, send};
use protoncord_hook::memory;
use std::sync::atomic::{AtomicBool, Ordering};

/// The text the send probe looks for.
pub const MARKER: &str = "protoncord-probe-7d3f";
const BLOCKED_PATH: &[u8] = b"/protoncord-blocked";

static MARKED: AtomicBool = AtomicBool::new(false);

pub fn install() {
    if std::env::var_os("PROTONCORD_PROBE_TELEMETRY").is_some() {
        let _ = send::OBSERVERS.set(send::Observers {
            body: |_| {},
            before_request: observe_telemetry_description,
            after_request: observe_telemetry,
            serialized: |_, _, _| {},
        });
        return;
    }
    if std::env::var_os("PROTONCORD_PROBE_TRACE").is_some() {
        let _ = send::OBSERVERS.set(send::Observers {
            body: trace_body,
            before_request: trace_before,
            after_request: trace_after,
            serialized: trace_serialized,
        });
        return;
    }
    if std::env::var_os("PROTONCORD_PROBE_SEND").is_none() {
        return;
    }
    let _ = send::OBSERVERS.set(send::Observers {
        body: observe_body,
        before_request: before_request,
        after_request: after_request,
        serialized: |_, _, _| {},
    });
}

/// The routes of the request on this thread, if it creates or edits a
/// message or reserves an upload.
fn traced(request: usize) -> Option<Vec<String>> {
    let paths = send::request_paths(request);
    paths
        .iter()
        .any(|path| path.starts_with("/channels/") && (path.contains("/messages") || path.contains("/attachments")))
        .then_some(paths)
}

/// A body's size and field names; never its values.
fn described(body: Option<(usize, usize)>) -> String {
    match body {
        Some((pointer, length)) => match memory::read(pointer, length) {
            Some(bytes) => format!("{pointer:#x}/{length} [{}]", send::field_names(&bytes)),
            None => format!("{pointer:#x}/{length} unreadable"),
        },
        None => "none".to_owned(),
    }
}

/// `PROTONCORD_PROBE_TRACE`: how each message and upload request passes the
/// gates. No message text is logged, and nothing is changed or stopped,
/// except that with `PROTONCORD_PROBE_CHANNEL` a message or upload for any
/// other conversation ends the process before it leaves.
fn trace_body(message: usize) {
    let word = |at: usize| memory::read_usize(message + at).unwrap_or(0);
    log(
        "trace",
        "INFO",
        &format!(
            "body: channel {} attachments (capacity {:#x}, length {}) text {:?} bytes from {}",
            word(0x228),
            word(0x110),
            word(0x120),
            string_at(message + 0xE0).map(|(_, _, length)| length),
            backtrace()
        ),
    );
}

fn trace_serialized(out: usize, value: usize, request: usize) {
    let Some(paths) = traced(request) else { return };
    let body = send::serialized_body(out).map(|(_, pointer, length)| (pointer, length));
    // A live check acts in one conversation only: a message or an upload
    // for any other never leaves.
    if let Some(only) = allowed_channel()
        && body.is_some()
        && !only_names(&paths, only)
    {
        log("probe", "ERROR", "a message or upload for another conversation; ending the process");
        std::process::abort();
    }
    let kind = if value == 0 { 0 } else { memory::read_usize(value).unwrap_or(1) };
    log(
        "trace",
        "INFO",
        &format!(
            "serialized: {paths:?} future {:#x} value kind {kind:#x} body {}",
            send::polling_future(),
            described(body)
        ),
    );
}

fn trace_before(request: usize) {
    let Some(paths) = traced(request) else { return };
    log(
        "trace",
        "INFO",
        &format!(
            "before: {paths:?} future {:#x} described body {}",
            send::polling_future(),
            described(crate::requests::body(request))
        ),
    );
}

fn trace_after(out: usize, request: usize) {
    let Some(paths) = traced(request) else { return };
    log("trace", "INFO", &format!("after: {paths:?} built body {}", described(send::find_json_body(out))));
}

/// Return addresses on the current stack inside Phoenix, as
/// `rva(function rva)`, for learning which code called a probe.
pub(crate) fn backtrace() -> String {
    unsafe extern "system" {
        fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut usize, hash: *mut u32) -> u16;
    }
    let Ok(image) = protoncord_hook::Image::main_module() else {
        return String::new();
    };
    let mut frames = [0usize; 64];
    // SAFETY: the buffer holds 64 entries.
    let count = unsafe { RtlCaptureStackBackTrace(1, 64, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    frames[..count]
        .iter()
        .filter_map(|&at| {
            let (start, _) = image.function(at)?;
            Some(format!("{:#x}({:#x})", at - image.base(), start - image.base()))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `String` (capacity, pointer, length) at `address`, if it is one.
fn string_at(address: usize) -> Option<(usize, usize, usize)> {
    let bytes = memory::read(address, 24)?;
    let word = |i: usize| usize::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
    let (capacity, pointer, length) = (word(0), word(1), word(2));
    (length <= capacity && capacity <= 1 << 20 && pointer > 0x10000 && pointer >> 47 == 0)
        .then_some((capacity, pointer, length))
}

fn text_at(address: usize) -> Option<String> {
    let (_, pointer, length) = string_at(address)?;
    memory::read(pointer, length).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Every offset chain, up to `depth` pointers deep from `address`, that
/// leads to a buffer containing `needle`.
fn find(address: usize, len: usize, needle: &[u8], path: &str, depth: u32, found: &mut Vec<String>) {
    let Some(bytes) = memory::read(address, len) else { return };
    if bytes.windows(needle.len()).any(|window| window == needle) {
        found.push(format!("{path} (inline)"));
    }
    for offset in (0..len.saturating_sub(16)).step_by(8) {
        let word = |i: usize| usize::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let (pointer, next) = (word(offset), word(offset + 8));
        if pointer < 0x10000 || pointer >> 47 != 0 {
            continue;
        }
        if (needle.len()..=1 << 20).contains(&next) {
            if let Some(buffer) = memory::read(pointer, next) {
                if let Some(at) = buffer.windows(needle.len()).position(|window| window == needle) {
                    found.push(format!("{path}+{offset:#x} -> buffer of {next} bytes, marker at {at}"));
                    continue;
                }
            }
        }
        if depth > 0 {
            find(pointer, 0x100, needle, &format!("{path}+{offset:#x}->"), depth - 1, found);
        }
    }
}

/// Every distinct buffer, up to `depth` pointers from `address`, holding
/// `needle`: (address, length, the 2 bytes after the needle).
fn buffers_with(address: usize, len: usize, needle: &[u8], depth: u32, found: &mut std::collections::BTreeSet<(usize, usize, String)>) {
    let Some(bytes) = memory::read(address, len) else { return };
    for offset in (0..len.saturating_sub(16)).step_by(8) {
        let word = |i: usize| usize::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let (pointer, next) = (word(offset), word(offset + 8));
        if pointer < 0x10000 || pointer >> 47 != 0 {
            continue;
        }
        if (needle.len()..=1 << 22).contains(&next)
            && let Some(buffer) = memory::read(pointer, next)
            && let Some(at) = buffer.windows(needle.len()).position(|window| window == needle)
        {
            let after = String::from_utf8_lossy(&buffer[at + needle.len()..(at + needle.len() + 2).min(buffer.len())]).into_owned();
            found.insert((pointer, next, after));
            continue;
        }
        if depth > 0 {
            buffers_with(pointer, 0x100, needle, depth - 1, found);
        }
    }
}

/// Where a telemetry request's description keeps its body: for metrics,
/// every (pointer, length) pair in it with the first bytes it points to.
fn observe_telemetry_description(request: usize) {
    let Some(path) = route(request) else { return };
    if !path.starts_with("/metrics") {
        return;
    }
    let Some(bytes) = memory::read(request, 0x240) else { return };
    let word = |i: usize| usize::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
    let pairs: Vec<String> = (0..0x238)
        .step_by(8)
        .filter(|&at| at != 0x1F0 && at != 0x1E8)
        .filter_map(|at| {
            let (pointer, length) = (word(at), word(at + 8));
            let head = memory::read(pointer, length.min(12)).filter(|_| (2..=1 << 24).contains(&length))?;
            Some(format!("+{at:#x}/{length}:{head:02x?}"))
        })
        .collect();
    log("probe", "INFO", &format!("telemetry description {path}: {}", pairs.join(" ")));
}

/// `PROTONCORD_PROBE_TELEMETRY`: whether the body Phoenix built for a
/// telemetry request is the description's body, and what its lists hold.
/// Logs addresses and two bytes, never contents, and skips the built
/// request's first word (the HTTP client).
fn observe_telemetry(out: usize, request: usize) {
    let Some(path) = route(request) else { return };
    if path.starts_with("/metrics") {
        let mut built = std::collections::BTreeSet::new();
        buffers_with(out, 0x100, b"\"metrics\":[", 3, &mut built);
        let found: Vec<String> = built
            .iter()
            .map(|(at, length, after)| {
                let head = memory::read(*at, 24).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
                format!("{at:x}/{length}:{after:?} head {head:?}")
            })
            .collect();
        let mut chains = Vec::new();
        find(out, 0x100, b"\"metrics\":[", "out", 4, &mut chains);
        log("probe", "INFO", &format!("telemetry chains {path}: {}", chains.join(" | ")));
        let emptied = !built.is_empty() && built.iter().all(|(_, _, after)| after.starts_with(']'));
        log("probe", "INFO", &format!("telemetry request {path}: built buffers with metrics lists: {}; metrics body empty: {emptied}", found.join(" | ")));
        return;
    }
    if !path.starts_with("/science") {
        return;
    }
    let needle = b"\"events\":[";
    let mut built = std::collections::BTreeSet::new();
    buffers_with(out + 8, 0xF8, needle, 3, &mut built);
    let mut described = std::collections::BTreeSet::new();
    buffers_with(request, 0x240, needle, 2, &mut described);
    // Heap buffers only: the needle itself is in this DLL's data.
    let shared: Vec<String> =
        built.intersection(&described).map(|(_, length, after)| format!("{length} bytes, lists start {after:?}")).collect();
    let emptied = !shared.is_empty() && built.intersection(&described).all(|(_, _, after)| after.starts_with(']'));
    log("probe", "INFO", &format!("telemetry request {path}: built from the described body: {}; body events empty: {emptied}", shared.join(", ")));
    if shared.is_empty() {
        let show = |set: &std::collections::BTreeSet<(usize, usize, String)>| {
            set.iter().map(|(at, length, after)| format!("{at:x}/{length}:{after:?}")).collect::<Vec<_>>().join(" ")
        };
        log("probe", "INFO", &format!("telemetry buffers {path}: built [{}] described [{}]", show(&built), show(&described)));
    }
}

/// Any message body at all marks the process for ending at its request,
/// not only one whose text is exactly the marker: a leftover draft once
/// changed the text and a message went out.
fn observe_body(message: usize) {
    MARKED.store(true, Ordering::SeqCst);
    let channel = memory::read_usize(message + 0x228).unwrap_or(0) as u64;
    if Some(channel) != allowed_channel() {
        log("probe", "ERROR", &format!("a message for channel {channel}, not the test conversation; ending the process"));
        std::process::abort();
    }
    let marker = text_at(message + 0xE0).is_some_and(|text| text.contains(MARKER));
    log("probe", "INFO", &format!("a message body is about to be built (marker text: {marker})"));
    // Which account the body gate sees, against the signed-in session's.
    let account = memory::read_usize(message + 0x230).unwrap_or(0) as u64;
    log(
        "probe",
        "INFO",
        &format!("body account {account}, session account {:?}", crate::session::account()),
    );
}

/// The only conversation the send probe may act in, from
/// `PROTONCORD_PROBE_CHANNEL`. Without it, every message ends the process.
fn allowed_channel() -> Option<u64> {
    std::env::var("PROTONCORD_PROBE_CHANNEL").ok()?.parse().ok()
}

/// Whether a request's routes name `only` and no other conversation.
/// Phoenix keeps a route's template beside the route itself (2498 does,
/// `/channels/:id/messages`); a template names none. Routes that name no
/// conversation at all do not pass.
fn only_names(paths: &[String], only: u64) -> bool {
    let mut named = paths.iter().filter_map(|path| path.split('/').nth(2)).filter(|id| !id.starts_with(':')).peekable();
    named.peek().is_some() && named.all(|id| id.parse::<u64>().ok() == Some(only))
}

/// The route of the request being built, as the send gates read it: the
/// first that is not a template.
fn route(request: usize) -> Option<String> {
    let paths = send::request_paths(request);
    let concrete = paths.iter().position(|path| !path.split('/').any(|part| part.starts_with(':')));
    paths.into_iter().nth(concrete.unwrap_or(0))
}

fn before_request(request: usize) {
    // Only the route is read: scanning whole requests on Phoenix's request
    // threads destabilized it.
    let path = route(request).unwrap_or_default();
    if path.ends_with("/typing") {
        let channel = path.split('/').nth(2).and_then(|id| id.parse::<u64>().ok());
        if channel.is_none() || channel != allowed_channel() {
            log("probe", "ERROR", "typing in another conversation; ending the process");
            std::process::abort();
        }
    }
    // An edit or delete of one message never leaves a probe: `after_request`
    // ends the process once it has logged how the request was built.
    let mut parts = path.trim_start_matches('/').split('/');
    if parts.next() == Some("channels")
        && parts.nth(1) == Some("messages")
        && parts.next().is_some_and(|id| id.parse::<u64>().is_ok())
        && parts.next().is_none()
    {
        MARKED.store(true, Ordering::SeqCst);
        log(
            "probe",
            "INFO",
            &format!("a request for one message, {path}, from {}", backtrace()),
        );
    }
    if path.ends_with("/typing") && !disarm(request + 0x218) {
        log("probe", "ERROR", "cannot disarm a typing indicator; ending the process");
        std::process::abort();
    }
    // Upload reservations never reach Discord from a probe: the drafts'
    // send path is learned from who asked for one.
    // In a protected conversation the transport gate refuses it itself.
    let protected = path.split('/').nth(2).and_then(|id| id.parse().ok()).is_some_and(crate::policy::channel_protected);
    if path.contains("/attachments") && !protected {
        log("probe", "INFO", &format!("upload reservation for {path} from {}", backtrace()));
        if !disarm(request + 0x218) {
            log("probe", "ERROR", "cannot disarm an upload reservation; ending the process");
            std::process::abort();
        }
        RESERVED.store(true, Ordering::SeqCst);
    }
}

static RESERVED: AtomicBool = AtomicBool::new(false);

fn words(address: usize, len: usize) -> String {
    let Some(bytes) = memory::read(address, len) else { return "unreadable".to_owned() };
    bytes
        .chunks(8)
        .enumerate()
        .map(|(i, word)| format!("{:#x}={:x}", i * 8, u64::from_le_bytes(word.try_into().unwrap())))
        .collect::<Vec<_>>()
        .join(" ")
}

fn after_request(out: usize, request: usize) {
    let path = route(request);
    if RESERVED.swap(false, Ordering::SeqCst) {
        let body = send::find_json_body(out).and_then(|(pointer, length)| memory::read(pointer, length.min(2048)));
        log("probe", "INFO", &format!("disarmed reservation body {:?}", body.map(|b| String::from_utf8_lossy(&b).into_owned())));
    }
    if path.as_deref().is_some_and(|path| path.contains("/channels/")) {
        let built = memory::read_usize(out + 0x68).unwrap_or(0);
        log("probe", "INFO", &format!("built {path:?}: out {} | built {}", words(out, 0x80), words(built, 0x100)));
    }
    if !MARKED.load(Ordering::SeqCst) {
        return;
    }
    let mut found = Vec::new();
    find(request, 0x240, MARKER.as_bytes(), "request", 3, &mut found);
    log("probe", "INFO", &format!("marker in the request description at: {}", found.join(" | ")));
    let body = send::find_json_body(out).and_then(|(pointer, length)| memory::read(pointer, length.min(4096)));
    log(
        "probe",
        "INFO",
        &format!(
            "marker request to {:?}; body {:?}",
            route(request),
            body.map(|bytes| String::from_utf8_lossy(&bytes).chars().take(300).collect::<String>())
        ),
    );
    let path = route(request).unwrap_or_default();
    // `live-edit` saves one edit of a message in the test conversation.
    let edits_test_conversation = allowed_channel().is_some_and(|channel| {
        path.strip_prefix(&format!("/channels/{channel}/messages/"))
            .is_some_and(|message| message.parse::<u64>().is_ok())
    });
    if std::env::var_os("PROTONCORD_PROBE_LET_EDIT").is_some() && edits_test_conversation {
        log("probe", "INFO", "letting the edit in the test conversation go");
        MARKED.store(false, Ordering::SeqCst);
        return;
    }
    log("probe", "INFO", "ending the process before the request is sent");
    std::process::abort();
}

/// Points a route String at a path Discord does not serve, so the request
/// has no effect. False if the String is too short to rewrite.
fn disarm(path: usize) -> bool {
    match string_at(path) {
        Some((capacity, pointer, _)) if capacity >= BLOCKED_PATH.len() => {
            // SAFETY: the String's buffer is writable and at least that long;
            // the new length keeps it valid UTF-8.
            unsafe {
                std::ptr::copy_nonoverlapping(BLOCKED_PATH.as_ptr(), pointer as *mut u8, BLOCKED_PATH.len());
                *((path + 16) as *mut usize) = BLOCKED_PATH.len();
            }
            log("probe", "INFO", "typing indicator disarmed");
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_name_no_conversation_and_others_end_the_check() {
        let paths = |list: &[&str]| list.iter().map(|path| path.to_string()).collect::<Vec<_>>();
        // 2498 keeps the template beside the route.
        assert!(only_names(&paths(&["/channels/:id/messages", "/channels/42/messages", "/channels/:id/messages"]), 42));
        assert!(only_names(&paths(&["/channels/42/attachments"]), 42));
        assert!(!only_names(&paths(&["/channels/:id/messages", "/channels/43/messages"]), 42));
        assert!(!only_names(&paths(&["/channels/42/messages", "/channels/43/messages"]), 42));
        // Nothing but templates, or no route at all, is not the allowed conversation.
        assert!(!only_names(&paths(&["/channels/:id/messages"]), 42));
        assert!(!only_names(&[], 42));
        assert!(!only_names(&paths(&["/channels/x/messages"]), 42));
    }
}
