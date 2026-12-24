//! Files the user adds to a message in a protected conversation.
//!
//! Phoenix uploads a draft attachment as soon as it is added, and only sends
//! a message whose drafts uploaded. In a protected conversation the draft's
//! upload reservation goes to Discord under a random name, and the upload
//! URL in Discord's answer is pointed at the host's loopback server: the
//! file never leaves the computer, and Phoenix shows the draft as usual.
//! The files are sealed and their ciphertext uploaded while the message is
//! still being written (`crate::presealed`); when it is sent, the body gate seals
//! its text for them and names the ciphertext in their place.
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
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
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
/// How many of a message's files are uploaded at once.
const UPLOADS: usize = 4;

struct Reserved {
    channel: u64,
    /// Held for upload hooks rather than protected.
    held: bool,
    /// The random name the reservation was sent under.
    disguise: String,
    /// The file's own name and type, if the reservation said them plainly.
    file: Option<(String, String)>,
    /// Counts reservations: the order files were added in.
    order: u64,
    at: Instant,
}

static ORDER: AtomicU64 = AtomicU64::new(1);

/// A draft's file, as Phoenix uploaded it.
pub(crate) type File = Arc<Zeroizing<Vec<u8>>>;

struct Draft {
    channel: u64,
    held: bool,
    /// Where the loopback server keeps the file.
    sink: String,
    file: Option<(String, String)>,
    /// Where Discord takes a held draft, if its file has to go there after
    /// all.
    url: Option<String>,
    order: u64,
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
    let files = described(body, names.len());
    if !disguise_names(channel, body, names, files, false) {
        return false;
    }
    crate::presealed::changed(channel);
    true
}

/// The name and type a reservation gives each of its `count` files, in
/// order. None where they cannot be told: such a file is sealed when its
/// message is sent and not before.
fn described(body: &[u8], count: usize) -> Vec<Option<(String, String)>> {
    let request: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let files = request["files"].as_array().filter(|files| files.len() == count);
    let text = |file: &serde_json::Value, key: &str| file[key].as_str().map(str::to_owned);
    (0..count)
        .map(|index| {
            let file = files?.get(index)?;
            Some((text(file, "filename")?, text(file, "original_content_type").unwrap_or_default()))
        })
        .collect()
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
    if count == 0 || !disguise_names(channel, body, held, vec![None; count], true) {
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
/// and remembers them as reserved, with what each of `files` says of its
/// file.
fn disguise_names(
    channel: u64,
    body: &mut [u8],
    names: Vec<(usize, usize)>,
    files: Vec<Option<(String, String)>>,
    held: bool,
) -> bool {
    let mut reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
    // Forgetting a waiting reservation to make room would let its file
    // upload to Discord as it is.
    reserved.retain(|entry| entry.at.elapsed() < ANSWER_TIME);
    if reserved.len() + names.len() > RESERVED_KEPT {
        log("drafts", "WARN", "too many protected drafts are being reserved at once");
        return false;
    }
    for ((start, end), file) in names.into_iter().zip(files) {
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
            file,
            order: ORDER.fetch_add(1, Ordering::Relaxed),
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
        // The value as JSON, quotes included.
        let url = entry.held.then(|| serde_json::from_slice(&body[start - 1..=end]).ok()).flatten();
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
                file: entry.file,
                url,
                order: entry.order,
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
    /// Where Discord takes each of them as Phoenix reserved it, for held
    /// ones.
    pub(crate) slots: Vec<Option<Slot>>,
}

/// The conversation of a message whose attachments were uploaded as
/// `uploaded`, and their files, if any is a draft on the loopback server.
pub(crate) fn claim(uploaded: &[String]) -> Option<Claimed> {
    let mut drafts = DRAFTS.lock().unwrap_or_else(PoisonError::into_inner);
    let drafts = drafts.as_mut()?;
    let found: Vec<Option<Draft>> = uploaded.iter().map(|name| drafts.remove(name)).collect();
    let channel = found.iter().flatten().next()?.channel;
    let held = found.iter().flatten().all(|draft| draft.held);
    let slots = found
        .iter()
        .zip(uploaded)
        .map(|(draft, uploaded)| {
            let url = draft.as_ref().filter(|draft| draft.held)?.url.clone()?;
            Some(Slot { uploaded: uploaded.clone(), url })
        })
        .collect();
    let files = found
        .into_iter()
        .map(|draft| {
            draft
                .filter(|draft| draft.channel == channel)
                .and_then(|draft| media::take_draft(&draft.sink))
        })
        .collect();
    Some(Claimed { channel, held, files, slots })
}

/// A protected draft in the composer, with its file.
pub(crate) struct Waiting {
    /// The name Phoenix's message will know it by.
    pub(crate) uploaded: String,
    pub(crate) name: String,
    /// The type Phoenix gave it, or nothing.
    pub(crate) declared: String,
    pub(crate) data: File,
}

/// The protected drafts in `channel`'s composer, in the order they were
/// added. None while one is still on its way here, or if what one is cannot
/// be told.
pub(crate) fn waiting(channel: u64) -> Option<Vec<Waiting>> {
    {
        let reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
        if reserved.iter().any(|entry| entry.channel == channel && !entry.held && entry.at.elapsed() < ANSWER_TIME) {
            return None;
        }
    }
    let drafts = DRAFTS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut found: Vec<(&String, &Draft)> =
        drafts.iter().flatten().filter(|(_, draft)| draft.channel == channel && !draft.held).collect();
    found.sort_by_key(|(_, draft)| draft.order);
    found
        .into_iter()
        .map(|(uploaded, draft)| {
            let (name, declared) = draft.file.clone()?;
            Some(Waiting { uploaded: uploaded.clone(), name, declared, data: media::draft(&draft.sink)? })
        })
        .collect()
}

/// Called once the file of the draft at `sink` is here.
pub(crate) fn arrived(sink: &str) {
    let channel = {
        let drafts = DRAFTS.lock().unwrap_or_else(PoisonError::into_inner);
        drafts.iter().flatten().find(|(_, draft)| draft.sink == sink && !draft.held).map(|(_, draft)| draft.channel)
    };
    if let Some(channel) = channel {
        crate::presealed::changed(channel);
    }
}

/// Called with the routes of a request Phoenix makes. One about an uploaded
/// file by its name is taken for a draft the user removed: its file goes at
/// once, and is not sealed with the others. Without such a request the
/// message finds other files sealed than its own, and is sealed whole.
pub(crate) fn removed(paths: &[String]) {
    let gone = paths.iter().filter_map(|path| path.strip_prefix("/attachments/")).find_map(|name| {
        let name = unescaped(name.split('?').next()?)?;
        DRAFTS.lock().unwrap_or_else(PoisonError::into_inner).as_mut()?.remove(&name)
    });
    if let Some(draft) = gone {
        media::take_draft(&draft.sink);
        if !draft.held {
            crate::presealed::changed(draft.channel);
        }
    }
}

/// The text a part of a path stands for, its `%2F` and the like read.
fn unescaped(part: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(part.len());
    let mut rest = part.as_bytes();
    while let [first, after @ ..] = rest {
        rest = after;
        if *first != b'%' {
            bytes.push(*first);
            continue;
        }
        let digit = |at: usize| after.get(at).and_then(|&digit| (digit as char).to_digit(16));
        bytes.push((digit(0)? * 16 + digit(1)?) as u8);
        rest = &after[2..];
    }
    String::from_utf8(bytes).ok()
}

/// Where Discord takes one file.
pub(crate) struct Slot {
    /// The name the message knows the upload by.
    pub(crate) uploaded: String,
    url: String,
}

#[cfg(test)]
impl Slot {
    pub(crate) fn at(uploaded: &str, url: &str) -> Self {
        Self { uploaded: uploaded.to_owned(), url: url.to_owned() }
    }
}

/// Uploads files to `channel` as `account`, who sends their message, and
/// returns each file's uploaded name once all of them are there.
pub(crate) fn upload(account: Option<u64>, channel: u64, files: &[(String, Vec<u8>)]) -> Result<Vec<String>, String> {
    upload_to(reserve(account, channel, files)?, files.to_vec())
}

/// Uploads each of `files` to its slot, and returns their uploaded names
/// once all of them are there.
pub(crate) fn upload_to(slots: Vec<Slot>, files: Vec<(String, Vec<u8>)>) -> Result<Vec<String>, String> {
    let uploaded = slots.iter().map(|slot| slot.uploaded.clone()).collect();
    Transfer::start(slots, files).wait()?;
    Ok(uploaded)
}

/// Encrypted files on their way to Discord's upload bucket. A message can
/// name them before they are there, and leaves once they are.
pub(crate) struct Transfer {
    progress: Mutex<Progress>,
    moved: Condvar,
    /// Cleared once nothing will be sent with them.
    wanted: AtomicBool,
}

#[derive(Clone)]
enum Progress {
    /// How many files are not there yet.
    Going(usize),
    /// All are there, or one could not be uploaded, and since when.
    Ended(Result<(), String>, Instant),
}

/// Puts a file at a URL while the last argument says that it is wanted, and
/// returns the answer's status.
type Put = fn(&str, &[u8], &(dyn Fn() -> bool + Sync)) -> Result<u32, String>;

impl Transfer {
    /// Uploads each of `files` to its slot. The bytes go only to Discord's
    /// upload bucket, without credentials.
    pub(crate) fn start(slots: Vec<Slot>, files: Vec<(String, Vec<u8>)>) -> Arc<Self> {
        Self::start_with(slots, files, net::upload_put)
    }

    pub(crate) fn start_with(slots: Vec<Slot>, files: Vec<(String, Vec<u8>)>, put: Put) -> Arc<Self> {
        let count = files.len();
        let begun = if count == 0 { Progress::Ended(Ok(()), Instant::now()) } else { Progress::Going(count) };
        let transfer = Arc::new(Self { progress: Mutex::new(begun), moved: Condvar::new(), wanted: AtomicBool::new(true) });
        let queue: VecDeque<(String, Vec<u8>)> = slots.into_iter().map(|slot| slot.url).zip(files.into_iter().map(|(_, bytes)| bytes)).collect();
        if queue.len() != count {
            transfer.end(Err("Discord reserved fewer uploads than asked".into()));
            return transfer;
        }
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..count.min(UPLOADS) {
            let (work, queue) = (Arc::clone(&transfer), Arc::clone(&queue));
            let started = std::thread::Builder::new().name("protoncord-upload".into()).spawn(move || {
                let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.run(&queue, put)));
                if done.is_err() {
                    work.end(Err("an upload stopped unexpectedly".into()));
                }
            });
            if started.is_err() {
                transfer.end(Err("no thread to upload an encrypted file".into()));
            }
        }
        transfer
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Uploads files of the queue until none is left or one fails.
    fn run(&self, queue: &Mutex<VecDeque<(String, Vec<u8>)>>, put: Put) {
        loop {
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
            let Some((url, bytes)) = next else { return };
            let going = || self.wanted.load(Ordering::Acquire) && matches!(*self.progress(), Progress::Going(_));
            if !going() {
                return self.end(Err("its message was not sent".into()));
            }
            match put(&url, &bytes, &going) {
                Ok(200..=299) => {
                    let mut progress = self.progress();
                    let Progress::Going(left) = &mut *progress else { return };
                    *left -= 1;
                    if *left == 0 {
                        *progress = Progress::Ended(Ok(()), Instant::now());
                        self.moved.notify_all();
                    }
                }
                Ok(status) => return self.end(Err(format!("Discord's upload bucket answered HTTP {status}"))),
                Err(error) => return self.end(Err(error)),
            }
        }
    }

    /// Says how the transfer ended, if nothing said so before.
    fn end(&self, result: Result<(), String>) {
        let mut progress = self.progress();
        if matches!(*progress, Progress::Going(_)) {
            *progress = Progress::Ended(result, Instant::now());
            self.moved.notify_all();
        }
    }

    /// Waits until every file is there, or one could not be uploaded.
    pub(crate) fn wait(&self) -> Result<(), String> {
        let progress = self
            .moved
            .wait_while(self.progress(), |progress| matches!(progress, Progress::Going(_)))
            .unwrap_or_else(PoisonError::into_inner);
        match &*progress {
            Progress::Ended(result, _) => result.clone(),
            Progress::Going(_) => Err("the upload did not end".into()),
        }
    }

    /// How it ended and when, if it has.
    pub(crate) fn ended(&self) -> Option<(bool, Instant)> {
        match &*self.progress() {
            Progress::Ended(result, at) => Some((result.is_ok(), *at)),
            Progress::Going(_) => None,
        }
    }

    /// Stops what is still being uploaded: no message will name it.
    pub(crate) fn abandon(&self) {
        self.wanted.store(false, Ordering::Release);
    }
}

/// Reserves an upload slot in `channel` as `account` for each of `files`,
/// in order.
pub(crate) fn reserve(account: Option<u64>, channel: u64, files: &[(String, Vec<u8>)]) -> Result<Vec<Slot>, String> {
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
    (0..files.len())
        .map(|index| {
            let id = index.to_string();
            let slot = slots["attachments"]
                .as_array()
                .and_then(|slots| {
                    slots
                        .iter()
                        .find(|slot| slot["id"].as_str() == Some(&id) || slot["id"].as_u64() == Some(index as u64))
                })
                .ok_or("Discord reserved fewer uploads than asked")?;
            let (Some(url), Some(uploaded)) = (slot["upload_url"].as_str(), slot["upload_filename"].as_str()) else {
                return Err("Discord's upload reservation is incomplete".to_owned());
            };
            Ok(Slot { uploaded: uploaded.to_owned(), url: url.to_owned() })
        })
        .collect()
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

        // Run here, not as tests of their own: the reservations are shared.
        held_reservations_keep_large_files_and_upload_as_is_without_a_sink();
        drafts_wait_with_their_files_until_they_are_sent_or_removed();
    }

    /// Reserves uploads for `files` (name, type) in `channel` as Phoenix does,
    /// and returns each one's uploaded name and where Discord's answer, as
    /// Phoenix gets it, says to upload it.
    fn reserved(channel: u64, files: &[(&str, &str)]) -> Vec<(String, String)> {
        let request: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(id, (name, kind))| {
                serde_json::json!({"id": id, "filename": name, "file_size": 5, "is_clip": false, "original_content_type": kind})
            })
            .collect();
        let mut request = serde_json::json!({ "files": request }).to_string().into_bytes();
        assert!(disguise(channel, &mut request));
        assert!(waiting(channel).is_none(), "Discord has not answered");
        let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
        let slots: Vec<_> = request["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| {
                let name = file["filename"].as_str().unwrap();
                serde_json::json!({
                    "id": file["id"], "upload_url": format!("https://bucket/x/{name}?{}", "s".repeat(300)),
                    "upload_filename": format!("abc/{name}"),
                })
            })
            .collect();
        let mut answer = serde_json::json!({ "attachments": slots }).to_string().into_bytes();
        assert_eq!(redirect(&mut answer), Some(Redirected { protected: files.len(), held: 0 }));
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        let text = |slot: &serde_json::Value, key: &str| slot[key].as_str().unwrap().to_owned();
        answer["attachments"].as_array().unwrap().iter().map(|slot| (text(slot, "upload_filename"), text(slot, "upload_url"))).collect()
    }

    /// Uploads `bytes` to `url` as Phoenix does.
    fn uploads(url: &str, bytes: &[u8]) {
        use std::io::{Read, Write};
        let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let mut stream = std::net::TcpStream::connect(host).unwrap();
        write!(stream, "PUT /{path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n\r\n", bytes.len()).unwrap();
        stream.write_all(bytes).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }

    fn drafts_wait_with_their_files_until_they_are_sent_or_removed() {
        const CHANNEL: u64 = 0xD4AF7;
        assert!(waiting(CHANNEL).is_some_and(|files| files.is_empty()));
        let first = reserved(CHANNEL, &[("holiday photograph.png", "image/png"), ("notes of the day.txt", "text/plain")]);
        let second = reserved(CHANNEL, &[("a third file here.bin", "")]);
        // They arrive in any order and stay in the one they were added in.
        uploads(&second[0].1, b"third");
        assert!(waiting(CHANNEL).is_none(), "two are still on their way");
        uploads(&first[1].1, b"notes");
        uploads(&first[0].1, b"photo");
        let listed = |files: Vec<Waiting>| -> Vec<(String, String, String, Vec<u8>)> {
            files.into_iter().map(|file| (file.uploaded, file.name, file.declared, file.data.to_vec())).collect()
        };
        let row = |slot: &(String, String), name: &str, kind: &str, data: &[u8]| {
            (slot.0.clone(), name.to_owned(), kind.to_owned(), data.to_vec())
        };
        assert_eq!(
            listed(waiting(CHANNEL).unwrap()),
            [
                row(&first[0], "holiday photograph.png", "image/png", b"photo"),
                row(&first[1], "notes of the day.txt", "text/plain", b"notes"),
                row(&second[0], "a third file here.bin", "", b"third"),
            ]
        );
        // The user removes one: Phoenix tells Discord by its uploaded name.
        removed(&["/channels/1/messages".into(), format!("/attachments/{}", first[1].0.replace('/', "%2F"))]);
        removed(&["/attachments/abc%2Funknown-file-name.png".into(), "/attachments/%2".into()]);
        let left = waiting(CHANNEL).unwrap();
        assert_eq!(left.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(), ["holiday photograph.png", "a third file here.bin"]);
        // Sent: what was listed before is still readable.
        let claimed = claim(&[first[0].0.clone(), second[0].0.clone()]).unwrap();
        assert!(!claimed.held && claimed.channel == CHANNEL);
        assert_eq!(claimed.files[1].as_ref().unwrap()[..], *b"third");
        assert_eq!(left[0].data[..], *b"photo");
        assert!(waiting(CHANNEL).is_some_and(|files| files.is_empty()));
    }

    #[test]
    fn a_name_in_a_path_is_read_as_it_was_written() {
        assert_eq!(unescaped("abc%2Fa%20b.png").as_deref(), Some("abc/a b.png"));
        assert_eq!(unescaped("abc/a.png").as_deref(), Some("abc/a.png"));
        for broken in ["%", "%2", "%zz", "%ff"] {
            assert_eq!(unescaped(broken), None, "{broken}");
        }
    }

    #[test]
    fn a_reservation_that_is_unclear_says_nothing_of_its_files() {
        let clear = br#"{"files":[{"filename":"a.png","original_content_type":"image/png"},{"filename":"b"}]}"#;
        let (a, b) = (("a.png".to_owned(), "image/png".to_owned()), ("b".to_owned(), String::new()));
        assert_eq!(described(clear, 2), [Some(a), Some(b)]);
        assert_eq!(described(clear, 3), [None, None, None]);
        assert_eq!(described(b"{", 1), [None]);
    }

    /// Slots and files for an upload of `sizes`, each to a URL of its own.
    fn outgoing(sizes: &[usize]) -> (Vec<Slot>, Vec<(String, Vec<u8>)>) {
        let slots = (0..sizes.len()).map(|index| Slot::at(&format!("slot/{index}"), &index.to_string())).collect();
        (slots, sizes.iter().map(|&size| ("pc.pcaf".to_owned(), vec![1; size])).collect())
    }

    #[test]
    fn files_are_uploaded_side_by_side_and_all_waited_for() {
        fn put(url: &str, bytes: &[u8], going: &(dyn Fn() -> bool + Sync)) -> Result<u32, String> {
            assert_eq!(url.parse::<usize>().unwrap() + 1, bytes.len(), "each to its own slot");
            assert!(going());
            std::thread::sleep(Duration::from_millis(100));
            Ok(200)
        }
        let (slots, files) = outgoing(&[1, 2, 3, 4]);
        let started = Instant::now();
        let transfer = Transfer::start_with(slots, files, put);
        assert!(transfer.ended().is_none());
        assert_eq!(transfer.wait(), Ok(()));
        assert!(started.elapsed() < Duration::from_millis(350), "one after another they take 400 ms");
        assert!(matches!(transfer.ended(), Some((true, _))));
        assert_eq!(Transfer::start_with(Vec::new(), Vec::new(), put).wait(), Ok(()));
        let (mut slots, files) = outgoing(&[1, 2]);
        slots.pop();
        assert!(Transfer::start_with(slots, files, put).wait().is_err());
    }

    #[test]
    fn one_file_that_fails_ends_the_upload() {
        fn put(url: &str, _: &[u8], going: &(dyn Fn() -> bool + Sync)) -> Result<u32, String> {
            match url {
                "0" => Ok(403),
                "1" => panic!("a fault while uploading"),
                // Goes on for as long as it is wanted.
                _ => {
                    while going() {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err("not wanted".into())
                }
            }
        }
        let (slots, files) = outgoing(&[1]);
        assert_eq!(Transfer::start_with(slots, files, put).wait(), Err("Discord's upload bucket answered HTTP 403".into()));
        let one = |url: &str| (vec![Slot::at("slot", url)], vec![("pc.pcaf".to_owned(), vec![1])]);
        let (slots, files) = one("1");
        assert!(Transfer::start_with(slots, files, put).wait().is_err(), "a fault is a failure, not a wait for ever");
        // The others stop with it, and one nobody wants stops by itself.
        let (slots, files) = outgoing(&[1, 1, 1, 1]);
        assert!(Transfer::start_with(slots.into_iter().rev().filter(|slot| slot.url != "1").collect(), files[1..].to_vec(), put).wait().is_err());
        let (slots, files) = one("2");
        let transfer = Transfer::start_with(slots, files, put);
        std::thread::sleep(Duration::from_millis(20));
        assert!(transfer.ended().is_none());
        transfer.abandon();
        assert_eq!(transfer.wait(), Err("not wanted".into()));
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
        // Where Phoenix would have uploaded it is kept, should it have to go
        // there after all.
        let slot = claimed.slots[0].as_ref().unwrap();
        assert_eq!(slot.uploaded, format!("abc/{small}"));
        assert_eq!(slot.url, format!("https://bucket/x/{small}?{}", "s".repeat(300)));
        assert!(claimed.slots[1].is_none(), "not held");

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
