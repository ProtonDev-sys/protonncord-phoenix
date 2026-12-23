//! A row's encrypted files, opened apart from its projection. A row with
//! files is projected at once with its text and a card for each file still
//! being opened. Workers here have the host fetch and open the files
//! (`open_sealed`), so a large video never passes through this process,
//! check what the host opened against the bundle, have it served, and ask
//! for the row again (`reproject`), which then projects with the files.
use super::*;
use pcem::attachment::Bundle;
use protoncord_phoenix_api::{CONFLICT, INVALID_STATE, Opened};
use serde_json::{Map, Value};
use std::{
    collections::HashSet,
    sync::{OnceLock, Weak, atomic::AtomicUsize},
};

/// How many files are opened at once, across every row.
const WORKERS: usize = 6;
/// How much of a file's plaintext the plugin reads: its metadata, and the
/// first bytes of the file to tell what kind it is.
const SNIFF: usize = 4 + 8192 + 64;
/// How much of a message's text sent as a file the plugin reads: its
/// metadata and as much text as a row shows, and a little more so a cut
/// shows as one.
const DETACHED: usize = 4 + 8192 + MAX_SHOWN_TEXT + 8;
/// The same of a message of the account's own, whose editor needs it all.
const OWN_DETACHED: usize = protoncord_phoenix_api::MAX_OPENED_PREFIX;
/// The most finished rows kept until their row is projected again.
const MOST_DONE: usize = 256;

/// A row's files: its conversation, its message and its bundle's
/// commitment, so an edit that sends new files is opened anew.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FileKey {
    /// `FileJobs::epoch` when it was asked for.
    epoch: u64,
    channel: u64,
    message: u64,
    root: [u8; 32],
}

/// What opening a row's files came to.
pub(crate) enum Finished {
    Opened {
        /// The message's own text, when it was sent as a file.
        text: Option<String>,
        files: Vec<Value>,
        /// It is a voice message.
        voice: bool,
    },
    Failed {
        /// What was fetched is not what was sealed, or does not match the
        /// bundle: opening it again cannot help, so no Retry is offered.
        altered: bool,
    },
}

struct Job {
    key: FileKey,
    channel: u64,
    message: u64,
    author: String,
    bundle: Arc<Bundle>,
    detached: Option<usize>,
    /// The attachments of the row's message as Phoenix held them when it was
    /// drawn, if it was.
    listed: Option<Vec<reader::RemoteFile>>,
    /// 1 once the files were looked up again after a failure.
    attempt: u8,
    /// The Discord attachments, in the bundle's order.
    rows: OnceLock<Vec<(u64, reader::RemoteFile)>>,
    opened: Mutex<Vec<Option<std::result::Result<Opened, Status>>>>,
    left: AtomicUsize,
}

enum Task {
    /// Look up the row's Discord attachments, then open each file.
    Prepare(Arc<Job>),
    Open(Arc<Job>, usize),
}

#[derive(Default)]
pub(crate) struct FileJobs {
    /// Counts `clear`: after one, the same files may be asked for again
    /// before the first download returns, whose late result is not theirs.
    epoch: u64,
    running: HashSet<FileKey>,
    done: VecDeque<(FileKey, Finished)>,
    /// Rows whose Discord attachments are still to be looked up.
    lookups: VecDeque<Arc<Job>>,
    /// Files ready to be fetched.
    downloads: VecDeque<(Arc<Job>, usize)>,
    /// How many files were taken since the last lookup.
    since_lookup: usize,
    workers: usize,
}

impl FileJobs {
    /// Forgets every row. Those whose files were still being opened are
    /// given back, conversation and message, to be asked for again: they
    /// would say that they are being decrypted for ever.
    #[must_use]
    pub(crate) fn clear(&mut self) -> Vec<(u64, u64)> {
        self.epoch = self.epoch.wrapping_add(1);
        self.done.clear();
        // Queued files still count down without being downloaded: the last
        // one gives back what its siblings already opened.
        self.lookups.clear();
        self.running.drain().map(|key| (key.channel, key.message)).collect()
    }

    /// What a worker does next: the files of rows already looked up, so the
    /// first of many rows shows before the last is looked up, with a lookup
    /// every fourth turn, so large files do not hold up the other rows.
    fn next(&mut self) -> Option<Task> {
        if (self.downloads.is_empty() || self.since_lookup >= 3)
            && let Some(job) = self.lookups.pop_front()
        {
            self.since_lookup = 0;
            return Some(Task::Prepare(job));
        }
        let (job, index) = self.downloads.pop_front()?;
        self.since_lookup += 1;
        Some(Task::Open(job, index))
    }

    fn finish(&mut self, key: FileKey, result: Finished) -> bool {
        if !self.running.remove(&key) {
            return false;
        }
        if self.done.len() == MOST_DONE {
            self.done.pop_front();
        }
        self.done.push_back((key, result));
        true
    }

    // Consume the result and its place in the eviction queue together.
    fn take(&mut self, key: FileKey) -> Option<Finished> {
        let index = self.done.iter().position(|(k, _)| *k == key)?;
        self.done.remove(index).map(|(_, result)| result)
    }
}

const RETRY: &str = "retry-files:";

/// The host supplies the channel of the row whose menu was clicked.
pub(super) fn retry_target(id: &str) -> Option<u64> {
    let raw = id.strip_prefix(RETRY)?;
    let message = raw.parse::<u64>().ok()?;
    (pcem::snowflake(raw) && message.to_string() == raw).then_some(message)
}

/// What a row's closed content is called: its text sent as a file, or its
/// files.
fn closed_noun(bundle: &Bundle, detached: Option<usize>) -> &'static str {
    match (detached, bundle.count()) {
        (Some(_), _) => "message",
        (None, 1) => "file",
        _ => "files",
    }
}

fn failed_row(message: u64, text: String, stickers: &[String], noun: &str, altered: bool) -> String {
    let mut text = with_stickers(text, stickers);
    if !text.is_empty() {
        text.push('\n');
    }
    let mut row = if altered {
        let was = if noun == "files" { "were" } else { "was" };
        text.push_str(&format!("🔒 The {noun} {was} altered or damaged."));
        serde_json::json!({ "tone": "danger" })
    } else {
        text.push_str(&format!("🔒 Could not open the {noun}. Retry in the message's menu."));
        serde_json::json!({
            "tone": "warning",
            "menu": [{ "id": format!("{RETRY}{message}"), "label": format!("Retry opening {noun}") }],
        })
    };
    row["text"] = Value::String(text);
    row["row_only"] = Value::Bool(true);
    row["replace_attachments"] = Value::Bool(true);
    row["attachments"] = Value::Array(Vec::new());
    row.to_string()
}

/// The label of file `index` of `count` while it is opened.
fn opening_label(index: usize, count: usize) -> String {
    if count == 1 { OPENING_FILE.to_owned() } else { format!("Decrypting file {} of {count}…", index + 1) }
}

const OPENING_FILE: &str = "Decrypting file…";

/// Discord may return attachments out of order. The detached text index
/// belongs to the bundle, and only the remaining files get numbered cards.
fn opening_cards(
    bundle: &Bundle,
    rows: &[reader::RemoteFile],
    channel: u64,
    detached: Option<usize>,
) -> Option<Vec<Value>> {
    let mut ordered = reader::validate_and_order(bundle, rows, channel).ok()?;
    if let Some(index) = detached {
        ordered.remove(index);
    }
    let count = ordered.len();
    let cards = ordered
        .into_iter()
        .enumerate()
        .map(|(index, (_, row))| {
            serde_json::json!({
                "id": row.id,
                "filename": opening_label(index, count),
                "size": row.size,
                "url": row.url,
                "proxy_url": row.url,
                "content_type": "application/octet-stream",
                "content_scan_version": LOCAL_CONTENT_SCAN_VERSION,
            })
        })
        .collect();
    Some(cards)
}

fn opening_row(
    bundle: &Bundle,
    channel: u64,
    detached: Option<usize>,
    mut text: String,
    stickers: &[String],
    listed: Option<&[reader::RemoteFile]>,
    cached: Option<&[reader::RemoteFile]>,
) -> String {
    // The row's own message can be older than what was looked up since, or
    // newer. Until one matches, hide the original opaque file cards.
    let cards = listed
        .and_then(|rows| opening_cards(bundle, rows, channel, detached))
        .or_else(|| cached.and_then(|rows| opening_cards(bundle, rows, channel, detached)));
    // The caption is the message's text; a detached text is not known yet.
    let quote = detached.is_none().then(|| with_stickers(text.clone(), stickers));
    if detached.is_some() && text.is_empty() {
        text.push_str("Decrypting message…");
    } else if cards.is_none() {
        if !text.is_empty() {
            text.push('\n');
        }
        match bundle.count() - usize::from(detached.is_some()) {
            0 | 1 => text.push_str(OPENING_FILE),
            count => text.push_str(&format!("Decrypting {count} files…")),
        }
    }
    row_json(&with_stickers(text, stickers), quote.as_deref(), Some(cards.unwrap_or_default()), 0)
}

impl Shared {
    /// The row's files if they are open, or else its text with a card for
    /// each file while they are opened. Starts opening them if nothing is.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn project_files(
        &self,
        channel: u64,
        message: u64,
        author: &str,
        text: String,
        stickers: &[String],
        bundle: Bundle,
        detached: Option<usize>,
        listed: Option<Vec<reader::RemoteFile>>,
    ) -> Option<String> {
        let bundle = Arc::new(bundle);
        let finished = {
            let mut jobs = self.files.lock().unwrap_or_else(PoisonError::into_inner);
            let key = FileKey { epoch: jobs.epoch, channel, message, root: bundle.root_hash() };
            let finished = jobs.take(key);
            if finished.is_none() && jobs.running.insert(key) {
                let job = Arc::new(Job {
                    key,
                    channel,
                    message,
                    author: author.to_owned(),
                    bundle: bundle.clone(),
                    detached,
                    listed: listed.clone(),
                    attempt: 0,
                    rows: OnceLock::new(),
                    opened: Mutex::new(Vec::new()),
                    left: AtomicUsize::new(0),
                });
                self.queue(&mut jobs, Task::Prepare(job));
                if jobs.workers == 0 {
                    // No thread to open them could be started: offer Retry
                    // instead of a row that says it is decrypting for ever.
                    jobs.lookups.pop_back();
                    jobs.running.remove(&key);
                    return Some(failed_row(message, text, stickers, closed_noun(&bundle, detached), false));
                }
            }
            finished
        };
        match finished {
            Some(Finished::Opened { text: own, files, voice }) => {
                let text = with_stickers(own.unwrap_or(text), stickers);
                Some(row_json(&text, Some(&text), Some(files), if voice { 1 << 13 } else { 0 }))
            }
            Some(Finished::Failed { altered }) => {
                Some(failed_row(message, text, stickers, closed_noun(&bundle, detached), altered))
            }
            None => {
                let cached = self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner).get(channel, message);
                Some(opening_row(&bundle, channel, detached, text, stickers, listed.as_deref(), cached.as_deref()))
            }
        }
    }

    fn queue(&self, jobs: &mut FileJobs, task: Task) {
        match task {
            Task::Prepare(job) => jobs.lookups.push_back(job),
            Task::Open(job, index) => jobs.downloads.push_back((job, index)),
        }
        self.files_ready.notify_one();
        if jobs.workers < WORKERS {
            let shared = self.this.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let started = std::thread::Builder::new()
                .name("secure-messaging-files".into())
                .spawn(move || work(&shared));
            if started.is_ok() {
                jobs.workers += 1;
            }
        }
    }

    fn finish(&self, job: &Job, finished: Finished) {
        {
            let mut jobs = self.files.lock().unwrap_or_else(PoisonError::into_inner);
            if !jobs.finish(job.key, finished) {
                // Cleared meanwhile: the account changed, and the row was
                // asked for again then, or the plugin stopped.
                return;
            }
        }
        let _ = self.messaging.reproject(job.channel, job.message);
    }

    fn prepare(&self, job: Arc<Job>) {
        let channel = job.channel;
        // Bind this lookup to the current account's metadata generation.
        // A late response must not populate the next account's cache.
        let (epoch, cached) = {
            let cache = self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner);
            (cache.epoch, cache.get(channel, job.message))
        };
        if !self.files.lock().unwrap_or_else(PoisonError::into_inner).running.contains(&job.key) {
            return;
        }
        // Discord is asked only about a message that is not on screen, one
        // whose list does not match its bundle, and one whose addresses do
        // not work any more.
        let fits = |rows: &Vec<reader::RemoteFile>| {
            job.attempt == 0 && reader::validate_and_order(&job.bundle, rows, channel).is_ok()
        };
        // One looked up before that does not match is looked up again.
        let refresh = cached.is_some();
        let known = job.listed.clone().filter(fits).or_else(|| cached.filter(fits));
        let rows = known.or_else(|| self.fetch_attachments_cached(epoch, channel, job.message, refresh || job.attempt > 0));
        let ordered = rows.as_deref().and_then(|rows| {
            reader::validate_and_order(&job.bundle, rows, channel)
                .ok()
                .map(|ordered| ordered.into_iter().map(|(id, row)| (id, row.clone())).collect::<Vec<_>>())
        });
        let Some(ordered) = ordered else {
            if job.attempt == 0 && rows.is_none() {
                // The lookup failed: look once more before the row offers
                // Retry. A freshly fetched list that does not match would
                // not match again.
                return self.refresh_files(&job);
            }
            // A fetched list that does not match the bundle stays so; a
            // lookup that failed may work later.
            return self.finish(&job, Finished::Failed { altered: rows.is_some() });
        };
        let count = ordered.len();
        *job.opened.lock().unwrap_or_else(PoisonError::into_inner) = (0..count).map(|_| None).collect();
        job.left.store(count, Ordering::Release);
        let _ = job.rows.set(ordered);
        // The row is asked for again once its files are open, and only then: a
        // second time could take the result first, and the other would start
        // the download over.
        let mut jobs = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        if !jobs.running.contains(&job.key) {
            return;
        }
        for index in 0..count {
            self.queue(&mut jobs, Task::Open(job.clone(), index));
        }
    }

    /// One automatic retry with fresh Discord metadata, shared by stale
    /// attachment lists and expired download addresses.
    fn refresh_files(&self, job: &Job) {
        let again = Arc::new(Job {
            key: job.key,
            channel: job.channel,
            message: job.message,
            author: job.author.clone(),
            bundle: job.bundle.clone(),
            detached: job.detached,
            listed: None,
            attempt: 1,
            rows: OnceLock::new(),
            opened: Mutex::new(Vec::new()),
            left: AtomicUsize::new(0),
        });
        let mut jobs = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        if jobs.running.contains(&job.key) {
            self.queue(&mut jobs, Task::Prepare(again));
        }
    }

    fn open_file(&self, job: Arc<Job>, index: usize) {
        let result = (|| {
            if !self.files.lock().unwrap_or_else(PoisonError::into_inner).running.contains(&job.key) {
                return Err(INVALID_STATE);
            }
            let (id, row) = job.rows.get().and_then(|rows| rows.get(index)).ok_or(INVALID_STATE)?;
            // A bundle that cannot seal this file does not describe it.
            let sealed = job.bundle.sealed(&job.channel.to_string(), &job.author, index).map_err(|_| CONFLICT)?;
            let prefix = match job.detached == Some(index) {
                true if self.is_own(&job) => OWN_DETACHED,
                true => DETACHED,
                false => SNIFF,
            };
            self.messaging
                .open_sealed(job.channel, *id, &row.url, row.size, &sealed.key, &sealed.nonce, sealed.aad.as_bytes(), prefix)
        })();
        if let Some(slot) = job.opened.lock().unwrap_or_else(PoisonError::into_inner).get_mut(index) {
            *slot = Some(result);
        }
        if job.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.complete(&job);
        }
    }

    /// Whether the row's message is the account's own.
    fn is_own(&self, job: &Job) -> bool {
        self.user().is_ok_and(|user| user.to_string() == job.author)
    }

    /// Every file of the row is back from the host: check them against the
    /// bundle and serve them, or drop them all.
    fn complete(&self, job: &Arc<Job>) {
        let opened: Vec<Option<std::result::Result<Opened, Status>>> =
            std::mem::take(&mut *job.opened.lock().unwrap_or_else(PoisonError::into_inner));
        let discard = |opened: &[Option<std::result::Result<Opened, Status>>]| {
            for file in opened.iter().flatten().flatten() {
                let _ = self.messaging.discard_opened(file.handle);
            }
        };
        if !self.files.lock().unwrap_or_else(PoisonError::into_inner).running.contains(&job.key) {
            return discard(&opened);
        }
        if opened.iter().any(|file| !matches!(file, Some(Ok(_)))) {
            discard(&opened);
            // A download may work later; a file that was fetched and did not
            // open under its key never will.
            let altered = opened.iter().any(|file| matches!(file, Some(Err(CONFLICT))));
            if job.attempt == 0 && !altered {
                return self.refresh_files(job);
            }
            return self.finish(job, Finished::Failed { altered });
        }
        let files: Vec<Opened> = opened.into_iter().flatten().flatten().collect();
        let digests: Vec<[u8; 32]> = files.iter().map(|file| file.digest).collect();
        let framed: Option<Vec<(pcem::attachment::FileInfo, usize)>> = job
            .bundle
            .commits_to(&digests)
            .then(|| {
                files
                    .iter()
                    .enumerate()
                    .map(|(index, file)| job.bundle.frame(index, &file.prefix, file.length).ok())
                    .collect()
            })
            .flatten();
        let Some(framed) = framed else {
            for file in &files {
                let _ = self.messaging.discard_opened(file.handle);
            }
            return self.finish(job, Finished::Failed { altered: true });
        };
        match self.serve(job, files, framed) {
            Ok(finished) => self.finish(job, finished),
            Err(altered) => self.finish(job, Finished::Failed { altered }),
        }
    }

    /// Serves the checked files and describes them as Discord attachments,
    /// or says whether what failed was the files themselves.
    fn serve(&self, job: &Job, files: Vec<Opened>, framed: Vec<(pcem::attachment::FileInfo, usize)>) -> std::result::Result<Finished, bool> {
        let rows = job.rows.get().ok_or(false)?;
        let mut altered = false;
        let mut text = None;
        let mut described = Vec::new();
        let mut handles: VecDeque<u64> = files.iter().map(|file| file.handle).collect();
        let result = (|| {
            for (index, (file, (info, start))) in files.iter().zip(framed).enumerate() {
                handles.pop_front();
                let body = file.prefix.get(start..)?;
                let mime = if job.detached == Some(index) {
                    let whole = start + body.len() == file.length;
                    let readable = match std::str::from_utf8(body) {
                        _ if info.name != pcem::attachment::DETACHED_NAME || info.mime != pcem::attachment::DETACHED_MIME => None,
                        Ok(all) => Some(all),
                        // A cut text ends where its last whole character does.
                        Err(error) if !whole && error.error_len().is_none() => {
                            std::str::from_utf8(&body[..error.valid_up_to()]).ok()
                        }
                        Err(_) => None,
                    };
                    let Some(readable) = readable else {
                        let _ = self.messaging.discard_opened(file.handle);
                        altered = true;
                        return None;
                    };
                    if whole && self.is_own(job) {
                        // For its editor, which cannot wait for the file.
                        self.long_texts
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .put(job.bundle.root_hash(), zeroize::Zeroizing::new(readable.to_owned()));
                    }
                    let (shown, all) = shown_text(readable);
                    text = Some(shown);
                    // The start of a text is longer than a row draws, so one
                    // that was not read whole is cut too.
                    if all {
                        let _ = self.messaging.discard_opened(file.handle);
                        continue;
                    }
                    WHOLE_TEXT_MIME.to_owned()
                } else {
                    effective_mime(&info.mime, &info.name, body)
                };
                let served = self.messaging.serve_opened(file.handle, job.message, index, start, &info.name, &mime).ok()?;
                let served: Value = serde_json::from_str(&served).ok()?;
                let url = served.get("url")?.as_str()?.to_owned();
                let sniffed = served
                    .get("width")
                    .and_then(Value::as_u64)
                    .zip(served.get("height").and_then(Value::as_u64))
                    .map(|(width, height)| (width as u32, height as u32));
                let dims = info.width.zip(info.height).or(sniffed).or_else(|| {
                    mime.starts_with("video/").then_some((1280, 720))
                });
                let id = rows.get(index).map_or(0, |(id, _)| *id);
                let mut object = Map::new();
                object.insert("id".into(), Value::String(id.to_string()));
                object.insert("filename".into(), Value::String(info.name.clone()));
                object.insert("size".into(), Value::from(info.size));
                object.insert("url".into(), Value::String(url.clone()));
                object.insert("proxy_url".into(), Value::String(url));
                object.insert("content_type".into(), Value::String(mime.clone()));
                object.insert("original_content_type".into(), Value::String(mime));
                object.insert("flags".into(), Value::from(if info.spoiler { 8u32 } else { 0u32 }));
                object.insert("content_scan_version".into(), Value::from(LOCAL_CONTENT_SCAN_VERSION));
                if let Some((width, height)) = dims {
                    object.insert("width".into(), Value::from(width));
                    object.insert("height".into(), Value::from(height));
                }
                if let Some(duration) = info.duration {
                    object.insert("duration_secs".into(), Value::from(duration));
                }
                if let Some(waveform) = &info.waveform {
                    object.insert("waveform".into(), Value::String(waveform.clone()));
                }
                if let Some(description) = &info.description {
                    object.insert("description".into(), Value::String(description.clone()));
                }
                described.push(Value::Object(object));
            }
            Some(())
        })();
        if result.is_none() {
            for handle in handles {
                let _ = self.messaging.discard_opened(handle);
            }
            return Err(altered);
        }
        let voice = described.len() == 1
            && described[0].get("duration_secs").is_some()
            && described[0].get("waveform").is_some();
        Ok(Finished::Opened { text, files: described, voice })
    }
}

/// A row's text with a line for each of its stickers.
pub(crate) fn with_stickers(mut text: String, stickers: &[String]) -> String {
    for name in stickers {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str("Sticker · ");
        text.push_str(name);
    }
    text
}

fn work(shared: &Weak<Shared>) {
    loop {
        let Some(this) = shared.upgrade() else { return };
        let task = {
            let mut jobs = this.files.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(task) = jobs.next() {
                    break Some(task);
                }
                let (next, timeout) = this
                    .files_ready
                    .wait_timeout(jobs, Duration::from_secs(30))
                    .unwrap_or_else(PoisonError::into_inner);
                jobs = next;
                if timeout.timed_out() && jobs.lookups.is_empty() && jobs.downloads.is_empty() {
                    // Idle: give the thread, and its link to the host, back.
                    jobs.workers = jobs.workers.saturating_sub(1);
                    break None;
                }
            }
        };
        let Some(task) = task else { return };
        match task {
            Task::Prepare(job) => this.prepare(job),
            Task::Open(job, index) => this.open_file(job, index),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failed_row_offers_retry_and_keeps_its_caption_and_stickers() {
        let message = 1250000000000000001;
        let row: Value = serde_json::from_str(&failed_row(message, "hi".into(), &["wave".into()], "files", false)).unwrap();
        assert_eq!(row["row_only"], true);
        assert_eq!(row["tone"], "warning");
        assert_eq!(row["replace_attachments"], true);
        assert_eq!(row["attachments"], serde_json::json!([]));
        assert!(row["text"].as_str().unwrap().starts_with("hi\nSticker · wave\n"));
        let action = &row["menu"][0];
        assert_eq!(action["label"], "Retry opening files");
        let id = action["id"].as_str().unwrap();
        assert!(id.len() <= 64 && id.bytes().all(|b| b.is_ascii_graphic()));
        assert_eq!(retry_target(id), Some(message));
        let detached: Value = serde_json::from_str(&failed_row(message, String::new(), &[], "message", false)).unwrap();
        assert_eq!(detached["menu"][0]["label"], "Retry opening message");
        // Files that are not what was sealed say so, and offer no Retry:
        // fetching them again cannot help.
        let altered: Value = serde_json::from_str(&failed_row(message, "hi".into(), &[], "file", true)).unwrap();
        assert_eq!(altered["text"], "hi\n🔒 The file was altered or damaged.");
        assert_eq!(altered["tone"], "danger");
        assert_eq!(altered["attachments"], serde_json::json!([]));
        assert!(altered.get("menu").is_none());
        for id in [
            "other:1", "retry-files:", "retry-files:0", "retry-files:02", "retry-files:1:2",
            "retry-files:18446744073709551616",
        ] {
            assert_eq!(retry_target(id), None);
        }
        let normal: Value = serde_json::from_str(&row_json("hi", Some("hi"), Some(Vec::new()), 0)).unwrap();
        assert!(normal.get("menu").is_none());
        assert_eq!(normal["quote"], "hi");
        // A failed row is no text of the message: nothing quotes it.
        assert!(altered.get("quote").is_none());
    }

    #[test]
    fn consuming_results_keeps_the_queue_bounded_across_retries() {
        let mut jobs = FileJobs::default();
        let key = FileKey { epoch: jobs.epoch, channel: 1, message: 2, root: [3; 32] };
        for _ in 0..MOST_DONE * 2 {
            assert!(jobs.running.insert(key));
            assert!(jobs.finish(key, Finished::Failed { altered: false }));
            assert!(matches!(jobs.take(key), Some(Finished::Failed { altered: false })));
        }
        assert!(jobs.done.is_empty());
        for i in 0..=MOST_DONE {
            let key = FileKey { message: i as u64, ..key };
            jobs.running.insert(key);
            assert!(jobs.finish(key, Finished::Failed { altered: false }));
        }
        assert!(jobs.take(FileKey { message: 0, ..key }).is_none());
        assert_eq!(jobs.done.len(), MOST_DONE);
        jobs.running.insert(key);
        assert_eq!(jobs.clear(), [(1, 2)], "a row still being opened is asked for again");
        assert!(!jobs.finish(key, Finished::Failed { altered: false }));
        assert!(jobs.done.is_empty());
    }

    #[test]
    fn files_are_fetched_before_more_rows_are_looked_up_without_holding_them_up() {
        use pcem::attachment::{self, File};
        let file = File { name: "a.txt", mime: "text/plain", data: b"hello", spoiler: false };
        let (wire, _) = attachment::seal("1250000000000000001", "1250000000000000002", "", &[file]).unwrap();
        let bundle = attachment::parse(&wire).unwrap().bundle.unwrap();
        let job = Arc::new(Job {
            key: FileKey { epoch: 0, channel: 1, message: 2, root: bundle.root_hash() },
            channel: 1,
            message: 2,
            author: "a".into(),
            bundle: Arc::new(bundle),
            detached: None,
            listed: None,
            attempt: 0,
            rows: OnceLock::new(),
            opened: Mutex::new(Vec::new()),
            left: AtomicUsize::new(0),
        });
        let mut jobs = FileJobs::default();
        jobs.lookups.push_back(job.clone());
        jobs.downloads.extend((0..4).map(|index| (job.clone(), index)));
        for _ in 0..3 {
            assert!(matches!(jobs.next(), Some(Task::Open(..))));
        }
        assert!(matches!(jobs.next(), Some(Task::Prepare(_))));
        assert!(matches!(jobs.next(), Some(Task::Open(..))));
        assert!(jobs.next().is_none());
    }

    #[test]
    fn cards_follow_bundle_order_and_do_not_count_detached_text() {
        use pcem::attachment::{self, File};
        let channel = 1250000000000000001;
        let file = |name| File { name, mime: "text/plain", data: b"hello", spoiler: false };
        let (secret, blobs) = attachment::seal(
            &channel.to_string(), "1250000000000000002", "", &[file("a.txt"), file("b.txt")],
        ).unwrap();
        let bundle = attachment::parse(&secret).unwrap().bundle.unwrap();
        let row = |i| {
            let filename = bundle.filename(i);
            let id = (1250000000000000003 + i as u64).to_string();
            let url = format!("https://cdn.discordapp.com/attachments/{channel}/{id}/{filename}");
            reader::RemoteFile { id, filename, url, size: blobs[i].len() }
        };
        let rows = [row(1), row(0)];
        let cards = opening_cards(&bundle, &rows, channel, None).unwrap();
        assert_eq!(cards[0]["id"], rows[1].id);
        assert_eq!(cards[0]["filename"], "Decrypting file 1 of 2…");
        for index in 0..2 {
            let visible = opening_cards(&bundle, &rows, channel, Some(index)).unwrap();
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0]["id"], rows[index].id);
            assert_eq!(visible[0]["filename"], "Decrypting file…");
        }
        assert!(opening_cards(&bundle, &rows[..1], channel, None).is_none());
        let stale = Some(&rows[..1]);
        let loading = |listed| -> Value {
            serde_json::from_str(&opening_row(&bundle, channel, None, "hi".into(), &[], listed, stale)).unwrap()
        };
        let waiting = loading(None);
        assert_eq!(waiting["replace_attachments"], true);
        assert_eq!(waiting["attachments"], serde_json::json!([]));
        assert_eq!(waiting["text"], "hi\nDecrypting 2 files…");
        let refreshed = loading(Some(&rows));
        assert_eq!(refreshed["text"], "hi");
        assert_eq!(refreshed["attachments"][0]["filename"], "Decrypting file 1 of 2…");
        assert!(refreshed.get("menu").is_none());
        // A row drawn before its files were known falls back to what was
        // looked up since.
        let fallback: Value = serde_json::from_str(&opening_row(
            &bundle, channel, None, "hi".into(), &[], Some(&rows[..1]), Some(&rows),
        )).unwrap();
        assert_eq!(fallback["attachments"][0]["filename"], "Decrypting file 1 of 2…");
        assert_eq!(closed_noun(&bundle, None), "files");
        assert_eq!(closed_noun(&bundle, Some(1)), "message");
    }

    #[test]
    fn cards_count_the_files_being_opened() {
        assert_eq!(opening_label(0, 1), "Decrypting file…");
        assert_eq!(opening_label(1, 3), "Decrypting file 2 of 3…");
    }

    #[test]
    fn a_detached_text_keeps_its_stickers() {
        assert_eq!(with_stickers("hi".into(), &["wave".into()]), "hi\nSticker · wave");
        assert_eq!(with_stickers(String::new(), &["wave".into()]), "Sticker · wave");
    }
}
