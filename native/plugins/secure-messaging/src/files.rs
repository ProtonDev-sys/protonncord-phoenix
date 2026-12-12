//! A row's encrypted files, opened apart from its projection. A row with
//! files is projected at once with its text and a card for each file still
//! being opened. Workers here have the host fetch and open the files
//! (`open_sealed`), so a large video never passes through this process,
//! check what the host opened against the bundle, have it served, and ask
//! for the row again (`reproject`), which then projects with the files.
use super::*;
use pcem::attachment::Bundle;
use protoncord_phoenix_api::Opened;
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
/// The most finished rows kept until their row is projected again.
const MOST_DONE: usize = 256;

/// A row's files: its conversation, its message and its bundle's
/// commitment, so an edit that sends new files is opened anew.
pub(crate) type FileKey = (u64, u64, [u8; 32]);

/// What opening a row's files came to.
pub(crate) enum Finished {
    Opened {
        /// The message's own text, when it was sent as a file.
        text: Option<String>,
        files: Vec<Value>,
        /// It is a voice message.
        voice: bool,
    },
    Failed,
}

struct Job {
    key: FileKey,
    channel: u64,
    message: u64,
    author: String,
    bundle: Arc<Bundle>,
    detached: Option<usize>,
    /// 1 once the files were looked up again after a failure.
    attempt: u8,
    /// The Discord attachments, in the bundle's order.
    rows: OnceLock<Vec<(u64, reader::RemoteFile)>>,
    opened: Mutex<Vec<Option<std::result::Result<Opened, ()>>>>,
    left: AtomicUsize,
}

enum Task {
    /// Look up the row's Discord attachments, then open each file.
    Prepare(Arc<Job>),
    Open(Arc<Job>, usize),
}

#[derive(Default)]
pub(crate) struct FileJobs {
    running: HashSet<FileKey>,
    done: HashMap<FileKey, Finished>,
    order: VecDeque<FileKey>,
    queue: VecDeque<Task>,
    workers: usize,
}

impl FileJobs {
    pub(crate) fn clear(&mut self) {
        self.running.clear();
        self.done.clear();
        self.order.clear();
        self.queue.clear();
    }
}

/// The label of file `index` of `count` while it is opened.
fn opening_label(index: usize, count: usize) -> String {
    if count == 1 { "Decrypting file…".to_owned() } else { format!("Decrypting file {} of {count}…", index + 1) }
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
        cached: Option<Vec<reader::RemoteFile>>,
    ) -> Option<String> {
        let key = (channel, message, bundle.root_hash());
        let count = bundle.count();
        let finished = {
            let mut jobs = self.files.lock().unwrap_or_else(PoisonError::into_inner);
            let finished = jobs.done.remove(&key);
            if finished.is_none() && !jobs.running.contains(&key) {
                let job = Arc::new(Job {
                    key,
                    channel,
                    message,
                    author: author.to_owned(),
                    bundle: Arc::new(bundle),
                    detached,
                    attempt: 0,
                    rows: OnceLock::new(),
                    opened: Mutex::new(Vec::new()),
                    left: AtomicUsize::new(0),
                });
                jobs.running.insert(key);
                self.queue(&mut jobs, Task::Prepare(job));
            }
            finished
        };
        match finished {
            Some(Finished::Opened { text: own, files, voice }) => {
                let text = with_stickers(own.unwrap_or(text), stickers);
                Some(row_json(&text, Some(files), if voice { 1 << 13 } else { 0 }))
            }
            Some(Finished::Failed) => {
                let note = "🔒 *The encrypted file could not be opened.*";
                let text = with_stickers(text, stickers);
                let text = if text.is_empty() { note.to_owned() } else { format!("{text}\n{note}") };
                Some(row_json(&text, Some(Vec::new()), 0))
            }
            None => {
                let text = if text.is_empty() && detached.is_some() { "Decrypting message…".to_owned() } else { text };
                let text = with_stickers(text, stickers);
                // The files' Discord attachments give the cards their sizes;
                // until they are known, the row keeps its own.
                let cards = cached.filter(|rows| rows.len() == count).map(|rows| {
                    rows.iter()
                        .enumerate()
                        .filter(|(index, _)| detached != Some(*index))
                        .map(|(index, row)| {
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
                        .collect()
                });
                Some(row_json(&text, cards, 0))
            }
        }
    }

    fn queue(&self, jobs: &mut FileJobs, task: Task) {
        jobs.queue.push_back(task);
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
            if !jobs.running.remove(&job.key) {
                // Cleared meanwhile: the account changed or the plugin
                // stopped. The row is opened again when it is drawn.
                return;
            }
            if jobs.done.insert(job.key, finished).is_none() {
                jobs.order.push_back(job.key);
            }
            while jobs.done.len() > MOST_DONE {
                let Some(oldest) = jobs.order.pop_front() else { break };
                jobs.done.remove(&oldest);
            }
        }
        let _ = self.messaging.reproject(job.channel, job.message);
    }

    fn prepare(&self, job: Arc<Job>) {
        let channel = job.channel;
        let cached = self.attachment_cache.lock().unwrap_or_else(PoisonError::into_inner).get(channel, job.message);
        let rows = if job.attempt == 0 { cached.clone() } else { None }
            .or_else(|| self.fetch_attachments_cached(channel, job.message, job.attempt > 0));
        let ordered = rows.as_deref().and_then(|rows| {
            reader::validate_and_order(&job.bundle, rows, channel)
                .ok()
                .map(|ordered| ordered.into_iter().map(|(id, row)| (id, row.clone())).collect::<Vec<_>>())
        });
        let Some(ordered) = ordered else {
            return self.finish(&job, Finished::Failed);
        };
        let count = ordered.len();
        *job.opened.lock().unwrap_or_else(PoisonError::into_inner) = (0..count).map(|_| None).collect();
        job.left.store(count, Ordering::Release);
        let _ = job.rows.set(ordered);
        if cached.is_none() && job.attempt == 0 {
            // The row can show the files' cards now.
            let _ = self.messaging.reproject(channel, job.message);
        }
        let mut jobs = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        for index in 0..count {
            self.queue(&mut jobs, Task::Open(job.clone(), index));
        }
    }

    fn open_file(&self, job: Arc<Job>, index: usize) {
        let result = (|| {
            let (id, row) = job.rows.get()?.get(index)?;
            let sealed = job.bundle.sealed(&job.channel.to_string(), &job.author, index).ok()?;
            let prefix = if job.detached == Some(index) { DETACHED } else { SNIFF };
            self.messaging
                .open_sealed(job.channel, *id, &row.url, row.size, &sealed.key, &sealed.nonce, sealed.aad.as_bytes(), prefix)
                .ok()
        })();
        if let Some(slot) = job.opened.lock().unwrap_or_else(PoisonError::into_inner).get_mut(index) {
            *slot = Some(result.ok_or(()));
        }
        if job.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.complete(&job);
        }
    }

    /// Every file of the row is back from the host: check them against the
    /// bundle and serve them, or drop them all.
    fn complete(&self, job: &Arc<Job>) {
        let opened: Vec<Option<std::result::Result<Opened, ()>>> =
            std::mem::take(&mut *job.opened.lock().unwrap_or_else(PoisonError::into_inner));
        let discard = |opened: &[Option<std::result::Result<Opened, ()>>]| {
            for file in opened.iter().flatten().flatten() {
                let _ = self.messaging.discard_opened(file.handle);
            }
        };
        if opened.iter().any(|file| !matches!(file, Some(Ok(_)))) {
            discard(&opened);
            if job.attempt == 0 {
                // A file's address may have expired: look them up again.
                let again = Arc::new(Job {
                    key: job.key,
                    channel: job.channel,
                    message: job.message,
                    author: job.author.clone(),
                    bundle: job.bundle.clone(),
                    detached: job.detached,
                    attempt: 1,
                    rows: OnceLock::new(),
                    opened: Mutex::new(Vec::new()),
                    left: AtomicUsize::new(0),
                });
                let mut jobs = self.files.lock().unwrap_or_else(PoisonError::into_inner);
                if jobs.running.contains(&job.key) {
                    self.queue(&mut jobs, Task::Prepare(again));
                }
                return;
            }
            return self.finish(job, Finished::Failed);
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
            return self.finish(job, Finished::Failed);
        };
        match self.serve(job, files, framed) {
            Some(finished) => self.finish(job, finished),
            None => self.finish(job, Finished::Failed),
        }
    }

    /// Serves the checked files and describes them as Discord attachments.
    fn serve(&self, job: &Job, files: Vec<Opened>, framed: Vec<(pcem::attachment::FileInfo, usize)>) -> Option<Finished> {
        let rows = job.rows.get()?;
        let mut text = None;
        let mut described = Vec::new();
        let mut handles: VecDeque<u64> = files.iter().map(|file| file.handle).collect();
        let result = (|| {
            for (index, (file, (info, start))) in files.iter().zip(framed).enumerate() {
                handles.pop_front();
                let body = file.prefix.get(start..)?;
                if job.detached == Some(index) {
                    let _ = self.messaging.discard_opened(file.handle);
                    if info.name != "message.txt" || info.mime != pcem::attachment::DETACHED_MIME {
                        return None;
                    }
                    let whole = start + body.len() == file.length;
                    let readable = match std::str::from_utf8(body) {
                        Ok(all) => all,
                        // A cut text ends where its last whole character does.
                        Err(error) if !whole && error.error_len().is_none() => {
                            std::str::from_utf8(&body[..error.valid_up_to()]).ok()?
                        }
                        Err(_) => return None,
                    };
                    let mut shown = shown_text(readable);
                    if !whole && !shown.ends_with("[First 48 KiB shown]") {
                        shown.push_str("\n[First 48 KiB shown]");
                    }
                    text = Some(shown);
                    continue;
                }
                let mime = effective_mime(&info.mime, &info.name, body);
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
            return None;
        }
        let voice = described.len() == 1
            && described[0].get("duration_secs").is_some()
            && described[0].get("waveform").is_some();
        Some(Finished::Opened { text, files: described, voice })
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
                if let Some(task) = jobs.queue.pop_front() {
                    break Some(task);
                }
                let (next, timeout) = this
                    .files_ready
                    .wait_timeout(jobs, Duration::from_secs(30))
                    .unwrap_or_else(PoisonError::into_inner);
                jobs = next;
                if timeout.timed_out() && jobs.queue.is_empty() {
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
