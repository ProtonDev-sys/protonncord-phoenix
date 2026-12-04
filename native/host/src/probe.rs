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
    if std::env::var_os("PROTONCORD_PROBE_SEND").is_none() {
        return;
    }
    let _ = send::OBSERVERS.set(send::Observers {
        body: observe_body,
        before_request: before_request,
        after_request: after_request,
    });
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

/// The route of the request being built, as the send gates read it.
fn route(request: usize) -> Option<String> {
    send::request_paths(request).into_iter().next()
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
