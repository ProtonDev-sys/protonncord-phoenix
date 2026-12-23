//! Files the user adds to a message in a protected conversation.
//!
//! Phoenix uploads a draft attachment as soon as it is added, and only sends
//! a message whose drafts uploaded. In a protected conversation the draft's
//! upload reservation goes to Discord under a random name, and the upload
//! URL in Discord's answer is pointed at the host's loopback server: the
//! file never leaves the computer, and Phoenix shows the draft as usual.
//! When the message is sent, the body gate seals its text and those files as
//! one encrypted message and uploads the ciphertext in their place.
//!
//! While a plugin's upload hook is set (`crate::uploads`), drafts in other
//! conversations are **held** the same way: reserved under random names and
//! uploaded to the loopback server. When the message is sent, the hooks get
//! each file, and the host uploads what they leave under the name they
//! leave. Unlike a protected draft, a held draft that cannot be kept on the
//! loopback server uploads to Discord as Phoenix meant it to.

use crate::{log, media, net, session};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

/// Reservations sent under random names, waiting for Discord's answer.
static RESERVED: Mutex<VecDeque<Reserved>> = Mutex::new(VecDeque::new());
/// Drafts whose upload goes to the loopback server, by uploaded filename.
static DRAFTS: Mutex<Option<HashMap<String, Draft>>> = Mutex::new(None);

const RESERVED_KEPT: usize = 32;
/// Discord answers a reservation within this time, or never.
const ANSWER_TIME: Duration = Duration::from_secs(30);
/// A draft can wait in the composer for a long time.
const DRAFT_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

struct Reserved {
    channel: u64,
    /// Held for upload hooks rather than protected.
    held: bool,
    /// The random name the reservation was sent under.
    disguise: String,
    at: Instant,
}

/// A draft's file, as Phoenix uploaded it.
pub(crate) type File = Zeroizing<Vec<u8>>;

struct Draft {
    channel: u64,
    held: bool,
    /// Where the loopback server keeps the file.
    sink: String,
    at: Instant,
}

/// The `[start, end)` byte ranges of the string values of `key` in a JSON
/// body, in order. The values may contain escapes.
fn values(body: &[u8], key: &str) -> Vec<(usize, usize)> {
    let pattern = format!("\"{key}\":\"");
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = memchr::memmem::find(&body[from..], pattern.as_bytes()) {
        let start = from + at + pattern.len();
        let mut end = start;
        while end < body.len() && body[end] != b'"' {
            end += if body[end] == b'\\' { 2 } else { 1 };
        }
        if end >= body.len() {
            break;
        }
        found.push((start, end));
        from = end + 1;
    }
    found
}

/// Random lowercase letters and digits.
fn random_name(length: usize) -> Option<String> {
    let token = media::random_token().ok()?;
    Some(token.chars().cycle().take(length).collect())
}

/// Gives the files of a protected conversation's upload reservation random
/// names of the same length, in place, so Discord never learns them. False
/// if the body could not be changed: it must then be refused.
pub(crate) fn disguise(channel: u64, body: &mut [u8]) -> bool {
    let names = values(body, "filename");
    if names.is_empty() {
        return false;
    }
    disguise_names(channel, body, names, false)
}

/// Holds the files of an upload reservation outside protected
/// conversations for upload hooks: those of at most `MAX_UPLOAD_FILE`
/// bytes get random names of the same length, in place, and their uploads
/// go to the loopback server. Returns how many were held.
pub(crate) fn hold(channel: u64, body: &mut [u8]) -> usize {
    let names = values(body, "filename");
    // A body seen again, at a later step of the same request, is held once.
    if held_already(body, &names) {
        return 0;
    }
    let Ok(request) = serde_json::from_slice::<serde_json::Value>(body) else { return 0 };
    let Some(files) = request["files"].as_array() else { return 0 };
    // The spans must be the files' own names, in order.
    if files.len() != names.len() || files.iter().any(|file| !file["filename"].is_string()) {
        return 0;
    }
    let held: Vec<_> = names
        .into_iter()
        .zip(files)
        .filter(|(_, file)| {
            file["file_size"].as_u64().is_some_and(|size| size as usize <= protoncord_phoenix_api::MAX_UPLOAD_FILE)
        })
        .map(|(span, _)| span)
        .collect();
    let count = held.len();
    if count == 0 || !disguise_names(channel, body, held, true) {
        return 0;
    }
    count
}

/// Whether any name at `names` is a held reservation's random name.
pub(crate) fn held_already(body: &[u8], names: &[(usize, usize)]) -> bool {
    let reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
    names.iter().any(|&(start, end)| {
        let name = &body[start..end];
        reserved.iter().any(|entry| entry.held && entry.disguise.as_bytes() == name)
    })
}

/// The `[start, end)` byte ranges of a body's file names.
pub(crate) fn file_names(body: &[u8]) -> Vec<(usize, usize)> {
    values(body, "filename")
}

/// Gives the names at `names` random names of the same length, in place,
/// and remembers them as reserved.
fn disguise_names(channel: u64, body: &mut [u8], names: Vec<(usize, usize)>, held: bool) -> bool {
    let mut reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
    // Forgetting a waiting reservation to make room would let its file
    // upload to Discord as it is.
    reserved.retain(|entry| entry.at.elapsed() < ANSWER_TIME);
    if reserved.len() + names.len() > RESERVED_KEPT {
        log("drafts", "WARN", "too many protected drafts are being reserved at once");
        return false;
    }
    for (start, end) in names {
        // The extension stays, as Discord's own type checks expect one.
        let value = &body[start..end];
        let stem = value
            .iter()
            .rposition(|&b| b == b'.')
            .filter(|&dot| {
                dot > 0 && value.len() - dot <= 8 && value[dot + 1..].iter().all(u8::is_ascii_alphanumeric)
            })
            .unwrap_or(value.len());
        let Some(random) = random_name(stem) else {
            return false;
        };
        body[start..start + stem].copy_from_slice(random.as_bytes());
        reserved.push_back(Reserved {
            channel,
            held,
            disguise: String::from_utf8_lossy(&body[start..end]).into_owned(),
            at: Instant::now(),
        });
    }
    true
}

/// Whether a reservation under a random name awaits Discord's answer.
pub(crate) fn awaiting() -> bool {
    let mut reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
    let protected = reserved.iter().filter(|entry| !entry.held).count();
    reserved.retain(|entry| entry.at.elapsed() < ANSWER_TIME);
    if reserved.iter().filter(|entry| !entry.held).count() < protected {
        log(
            "drafts",
            "ERROR",
            "Discord's answer to a protected draft's upload reservation was not seen; that file may have been uploaded unencrypted",
        );
    }
    !reserved.is_empty()
}

/// How many uploads of an answer were pointed at the loopback server.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Redirected {
    pub(crate) protected: usize,
    pub(crate) held: usize,
}

/// Points the upload URLs of Discord's answer to a disguised reservation at
/// the loopback server, in place. `None` if `body` was no such answer.
pub(crate) fn redirect(body: &mut [u8]) -> Option<Redirected> {
    let (urls, uploaded) = (values(body, "upload_url"), values(body, "upload_filename"));
    if urls.is_empty() || urls.len() != uploaded.len() {
        return None;
    }
    let mut reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
    let mut drafts = DRAFTS.lock().unwrap_or_else(PoisonError::into_inner);
    let drafts = drafts.get_or_insert_with(HashMap::new);
    drafts.retain(|_, draft| {
        let keep = draft.at.elapsed() < DRAFT_LIFETIME;
        if !keep {
            media::take_draft(&draft.sink);
        }
        keep
    });
    let mut redirected = None::<Redirected>;
    for (&(start, end), &(name_start, name_end)) in urls.iter().zip(&uploaded) {
        let name = String::from_utf8_lossy(&body[name_start..name_end]).into_owned();
        let Some(index) = reserved
            .iter()
            .position(|entry| name.rsplit_once('/').is_some_and(|(_, file)| file == entry.disguise))
        else {
            continue;
        };
        let entry = reserved.remove(index).expect("found above");
        let counts = redirected.get_or_insert_with(Redirected::default);
        let sink = media::draft_sink().ok().and_then(|(sink, url)| {
            let fits = put(body, (start, end), &url);
            if !fits {
                media::take_draft(&sink);
            }
            fits.then_some(sink)
        });
        let Some(sink) = sink else {
            if entry.held {
                // A held draft uploads to Discord as it is, unhooked.
                log("drafts", "WARN", "the loopback server cannot take a draft; it uploads as it is");
                continue;
            }
            // Discord's URL never stays: without a place on the loopback
            // server the draft gets no URL at all, and its upload fails.
            put(body, (start, end), "");
            log("drafts", "ERROR", "the loopback server cannot take a protected draft; its upload was stopped");
            continue;
        };
        if entry.held {
            counts.held += 1;
        } else {
            counts.protected += 1;
        }
        drafts.insert(
            name,
            Draft {
                channel: entry.channel,
                held: entry.held,
                sink,
                at: Instant::now(),
            },
        );
    }
    redirected
}

/// Writes `url` over the string value at `[start, end)` of a JSON body. The
/// rest of the old span, closing quote included, becomes whitespace after
/// the value. False if `url` is longer than the old value.
fn put(body: &mut [u8], (start, end): (usize, usize), url: &str) -> bool {
    if url.len() > end - start {
        return false;
    }
    body[start..start + url.len()].copy_from_slice(url.as_bytes());
    body[start + url.len()] = b'"';
    body[start + url.len() + 1..=end].fill(b' ');
    true
}

/// A message's drafts that went to the loopback server.
pub(crate) struct Claimed {
    pub(crate) channel: u64,
    /// Whether every one was held for upload hooks, none protected.
    pub(crate) held: bool,
    /// Each attachment's file, in order: `None` for one that was not such
    /// a draft or never reached the loopback server.
    pub(crate) files: Vec<Option<File>>,
}

/// The conversation of a message whose attachments were uploaded as
/// `uploaded`, and their files, if any is a draft on the loopback server.
pub(crate) fn claim(uploaded: &[String]) -> Option<Claimed> {
    let mut drafts = DRAFTS.lock().unwrap_or_else(PoisonError::into_inner);
    let drafts = drafts.as_mut()?;
    let found: Vec<Option<Draft>> = uploaded.iter().map(|name| drafts.remove(name)).collect();
    let channel = found.iter().flatten().next()?.channel;
    let held = found.iter().flatten().all(|draft| draft.held);
    let files = found
        .into_iter()
        .map(|draft| {
            draft
                .filter(|draft| draft.channel == channel)
                .and_then(|draft| media::take_draft(&draft.sink))
        })
        .collect();
    Some(Claimed { channel, held, files })
}

/// Reserves upload slots for encrypted files in `channel` as `account`, who
/// sends their message, and uploads them, returning each file's uploaded
/// name. The bytes go only to Discord's upload bucket, without credentials.
pub(crate) fn upload(account: Option<u64>, channel: u64, files: &[(String, Vec<u8>)]) -> Result<Vec<String>, String> {
    let request: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(index, (name, bytes))| {
            serde_json::json!({"id": index.to_string(), "filename": name, "file_size": bytes.len()})
        })
        .collect();
    let body = serde_json::json!({ "files": request }).to_string();
    let response = session::json_as(account, "POST", &format!("/channels/{channel}/attachments"), Some(&body))?;
    let slots: serde_json::Value =
        serde_json::from_slice(&response).map_err(|_| "Discord's upload reservation is unreadable")?;
    let mut uploaded = Vec::with_capacity(files.len());
    for (index, (_, bytes)) in files.iter().enumerate() {
        let id = index.to_string();
        let slot = slots["attachments"]
            .as_array()
            .and_then(|slots| {
                slots
                    .iter()
                    .find(|slot| slot["id"].as_str() == Some(&id) || slot["id"].as_u64() == Some(index as u64))
            })
            .ok_or("Discord reserved fewer uploads than asked")?;
        let (Some(url), Some(name)) = (slot["upload_url"].as_str(), slot["upload_filename"].as_str()) else {
            return Err("Discord's upload reservation is incomplete".into());
        };
        let status = net::upload_put(url, bytes)?;
        if !(200..300).contains(&status) {
            return Err(format!("Discord's upload bucket answered HTTP {status}"));
        }
        uploaded.push(name.to_owned());
    }
    Ok(uploaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disguised_reservations_are_redirected_in_place() {
        let mut request =
            br#"{"files":[{"id":"1","filename":"holiday photo.png","file_size":34,"is_clip":false}]}"#.to_vec();
        let length = request.len();
        assert!(disguise(7, &mut request));
        assert_eq!(request.len(), length);
        let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
        let disguise = request["files"][0]["filename"].as_str().unwrap().to_owned();
        assert_eq!(disguise.len(), "holiday photo.png".len());
        assert!(disguise.ends_with(".png") && !disguise.contains("holiday"));
        assert!(awaiting());

        let url = format!(
            "https://discord-attachments-uploads-prd.storage.googleapis.com/x/{disguise}?{}",
            "s".repeat(300)
        );
        let mut answer = serde_json::json!({
            "attachments": [{"id": 1, "upload_url": url, "upload_filename": format!("abc/{disguise}")}],
        })
        .to_string()
        .into_bytes();
        let length = answer.len();
        assert_eq!(redirect(&mut answer), Some(Redirected { protected: 1, held: 0 }));
        assert_eq!(answer.len(), length);
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert!(answer["attachments"][0]["upload_url"].as_str().unwrap().starts_with("http://127.0.0.1:"));
        assert_eq!(answer["attachments"][0]["upload_filename"].as_str().unwrap(), format!("abc/{disguise}"));
        assert!(!awaiting());

        let claimed = claim(&[format!("abc/{disguise}")]).unwrap();
        assert_eq!(claimed.channel, 7);
        assert!(!claimed.held);
        // Phoenix has not uploaded to the loopback server here.
        assert!(claimed.files[0].is_none());
        assert!(claim(&[format!("abc/{disguise}")]).is_none());

        // An answer whose URL cannot be pointed at the loopback server keeps
        // no URL: the draft is never uploaded to Discord as it is.
        let mut request = br#"{"files":[{"id":"1","filename":"b.png","file_size":3}]}"#.to_vec();
        assert!(super::disguise(7, &mut request));
        let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
        let disguise = request["files"][0]["filename"].as_str().unwrap().to_owned();
        let mut answer = serde_json::json!({
            "attachments": [{"id": 1, "upload_url": "https://bucket/x", "upload_filename": format!("abc/{disguise}")}],
        })
        .to_string()
        .into_bytes();
        assert_eq!(redirect(&mut answer), Some(Redirected::default()));
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["attachments"][0]["upload_url"].as_str(), Some(""));
        assert!(!awaiting());
        assert!(claim(&[format!("abc/{disguise}")]).is_none());

        // More reservations than are remembered are refused, not forgotten.
        let files: Vec<_> = (0..=RESERVED_KEPT).map(|id| serde_json::json!({"id": id, "filename": "c.png"})).collect();
        let request = serde_json::json!({ "files": files }).to_string().into_bytes();
        let mut refused = request.clone();
        assert!(!super::disguise(7, &mut refused));
        assert_eq!(refused, request);
        assert!(!awaiting());

        // Run here, not as a test of its own: the reservations are shared.
        held_reservations_keep_large_files_and_upload_as_is_without_a_sink();
    }

    fn held_reservations_keep_large_files_and_upload_as_is_without_a_sink() {
        let mut request = serde_json::json!({"files": [
            {"id": "1", "filename": "small.png", "file_size": 34, "is_clip": false},
            {"id": "2", "filename": "large.bin", "file_size": protoncord_phoenix_api::MAX_UPLOAD_FILE + 1, "is_clip": false},
        ]})
        .to_string()
        .into_bytes();
        let length = request.len();
        assert_eq!(hold(9, &mut request), 1);
        assert_eq!(request.len(), length);
        // The same body seen at a later step is held once.
        let once = request.clone();
        assert!(held_already(&request, &file_names(&request)));
        assert_eq!(hold(9, &mut request), 0);
        assert_eq!(request, once);
        let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
        let small = request["files"][0]["filename"].as_str().unwrap().to_owned();
        assert!(small.ends_with(".png") && small != "small.png" && small.len() == "small.png".len());
        assert_eq!(request["files"][1]["filename"], "large.bin");

        // Discord's answer: the held file goes to the loopback server.
        let mut answer = serde_json::json!({"attachments": [
            {"id": 1, "upload_url": format!("https://bucket/x/{small}?{}", "s".repeat(300)), "upload_filename": format!("abc/{small}")},
            {"id": 2, "upload_url": "https://bucket/y/large.bin", "upload_filename": "abc/large.bin"},
        ]})
        .to_string()
        .into_bytes();
        assert_eq!(redirect(&mut answer), Some(Redirected { protected: 0, held: 1 }));
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert!(answer["attachments"][0]["upload_url"].as_str().unwrap().starts_with("http://127.0.0.1:"));
        assert_eq!(answer["attachments"][1]["upload_url"], "https://bucket/y/large.bin");
        let claimed = claim(&[format!("abc/{small}"), "abc/large.bin".to_owned()]).unwrap();
        assert!(claimed.held && claimed.channel == 9 && claimed.files.len() == 2);

        // A held draft whose URL cannot be pointed at the loopback server
        // keeps Discord's.
        let mut request = br#"{"files":[{"id":"1","filename":"c.png","file_size":3}]}"#.to_vec();
        assert_eq!(hold(9, &mut request), 1);
        let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
        let disguise = request["files"][0]["filename"].as_str().unwrap().to_owned();
        let url = format!("https://b/{disguise}");
        let mut answer = serde_json::json!({
            "attachments": [{"id": 1, "upload_url": url, "upload_filename": format!("abc/{disguise}")}],
        })
        .to_string()
        .into_bytes();
        assert_eq!(redirect(&mut answer), Some(Redirected::default()));
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["attachments"][0]["upload_url"].as_str(), Some(url.as_str()));

        // A body whose names cannot be matched to its files holds none.
        let mut odd = br#"{"files":[{"id":"1","file_size":3}],"filename":"x.png"}"#.to_vec();
        assert_eq!(hold(9, &mut odd), 0);
    }
}
