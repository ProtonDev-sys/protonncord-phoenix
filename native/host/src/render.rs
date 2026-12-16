//! `protoncord.render`: plugins change how messages are drawn in chat.
//!
//! Each message a chat row or the timeline is about to show is described to
//! every renderer once per revision, on worker threads of the host's, and
//! their answers are kept by message ID and revision. Rows never wait for a
//! plugin: a message is drawn as it is until its answer arrives, and then
//! drawn again.
//!
//! Changed text is drawn by giving the row a `Message` and `PreparedMessage`
//! rebuilt with that text, as projection.rs does for Secure Messaging, and
//! hidden messages are left out where the timeline is built, beside the
//! blocked-user filter (blocked_messages.rs).

use crate::{blocked_messages, log, menus, projection, spans, window};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
};

/// Given `(channel, message, guild, json)`, a plugin's answer, if it has one.
pub(crate) type Renderer = Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;

struct Registered {
    owner: u64,
    may_hide: bool,
    render: Arc<Renderer>,
}

static RENDERERS: RwLock<Vec<Registered>> = RwLock::new(Vec::new());
/// Some renderer is set: the row and timeline hooks look at messages.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Some renderer may hide messages: the timeline filter runs.
static HIDING: AtomicBool = AtomicBool::new(false);
/// Raised whenever what a renderer answers may have changed; an answer
/// from an older epoch is shown until the new one arrives.
static EPOCH: AtomicU64 = AtomicU64::new(1);
/// Some row is waiting to draw again.
static REBUILDS: AtomicBool = AtomicBool::new(false);

/// The longest message text described to renderers and the longest text
/// one may have drawn instead.
const MAX_TEXT: usize = 16 << 10;
/// Lines of small text under a message, and the length of each.
const MAX_ACCESSORIES: usize = 8;
const MAX_ACCESSORY: usize = 300;
/// Answers kept; the least recently drawn quarter goes when full.
const MAX_ENTRIES: usize = 1024;
const WORKERS: usize = 2;

// `StickerItem` is 0x28 bytes: the name `String` at +0x00, the ID at +0x18
// and the format at +0x20. `Message` and `ArcInner<User>` field offsets come
// from `projection::message_layout()`.
const STICKER_SIZE: usize = 0x28;
const STICKER_ID: usize = 0x18;
/// Discord allows three stickers on a message.
const MAX_STICKERS: usize = 3;
/// Discord's epoch, in milliseconds since 1970.
const DISCORD_EPOCH: u64 = 1_420_070_400_000;

pub(crate) fn set_renderer(owner: u64, may_hide: bool, render: Option<Renderer>) {
    let mut renderers = RENDERERS.write().unwrap_or_else(PoisonError::into_inner);
    let had = renderers.iter().any(|entry| entry.owner == owner);
    renderers.retain(|entry| entry.owner != owner);
    let set = render.is_some();
    if let Some(render) = render {
        renderers.push(Registered { owner, may_hide, render: Arc::new(render) });
    }
    ACTIVE.store(!renderers.is_empty(), Ordering::Release);
    HIDING.store(renderers.iter().any(|entry| entry.may_hide), Ordering::Release);
    drop(renderers);
    spans::forget_links();
    if had && !set {
        forget_all();
    } else {
        EPOCH.fetch_add(1, Ordering::AcqRel);
        window::refresh();
    }
    if set {
        log("render", "INFO", &format!("a plugin draws messages{}", if may_hide { " and may hide them" } else { "" }));
        if may_hide && !blocked_messages::installed() {
            log("render", "WARN", "this Phoenix build's chat timeline is not hooked, so no message can be hidden");
        }
    }
}

pub(crate) fn revoke(owner: u64) {
    let had = RENDERERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|entry| entry.owner == owner);
    if had {
        set_renderer(owner, false, None);
    }
}

/// `owner`'s answers changed: every message shown is asked about again,
/// keeping what it shows until the new answer arrives.
pub(crate) fn refresh(owner: u64) {
    let set = RENDERERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|entry| entry.owner == owner);
    if set {
        // Links are styled again as the new answers arrive.
        spans::forget_links();
        EPOCH.fetch_add(1, Ordering::AcqRel);
        window::refresh();
        blocked_messages::refilter();
    }
}

/// Drops every answer, so messages are drawn as they are until asked
/// about again: used when a renderer goes, whose answers must go with it.
fn forget_all() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Cache { entries, rebuild, .. } = &mut *cache;
    for (id, entry) in entries.iter() {
        if entry.drawn.is_some() || entry.answer.as_ref().is_some_and(|answer| answer.hide) {
            rebuild.insert(*id);
            REBUILDS.store(true, Ordering::Release);
        }
    }
    entries.clear();
    drop(cache);
    window::refresh();
    blocked_messages::refilter();
}

pub(crate) fn hiding() -> bool {
    HIDING.load(Ordering::Acquire)
}

// ---------------------------------------------------------------------------
// What a renderer is told and answers

/// A message as read from Phoenix's memory, owned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) id: u64,
    pub(crate) channel: u64,
    pub(crate) guild: u64,
    author: u64,
    username: String,
    global_name: Option<String>,
    bot: bool,
    pub(crate) content: String,
    kind: u8,
    flags: u32,
    attachments: usize,
    embeds: usize,
    stickers: Vec<Sticker>,
}

/// One of a message's stickers: its ID and name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sticker {
    pub(crate) id: u64,
    pub(crate) name: String,
}

impl Snapshot {
    #[cfg(test)]
    pub(crate) fn for_tests(id: u64, channel: u64, content: &str) -> Self {
        Self {
            id,
            channel,
            guild: 0,
            author: 3,
            username: "someone".into(),
            global_name: None,
            bot: false,
            content: content.into(),
            kind: 0,
            flags: 0,
            attachments: 0,
            embeds: 0,
            stickers: Vec::new(),
        }
    }

    /// The JSON a renderer is given, with `content` as the renderers
    /// before it left the text.
    pub(crate) fn describe(&self, content: &str) -> String {
        serde_json::json!({
            "id": self.id.to_string(),
            "channel_id": self.channel.to_string(),
            "guild_id": (self.guild != 0).then(|| self.guild.to_string()),
            "author": {
                "id": self.author.to_string(),
                "username": self.username,
                "global_name": self.global_name,
                "bot": self.bot,
            },
            "content": content,
            "type": self.kind,
            "flags": self.flags,
            "timestamp": (self.id >> 22) + DISCORD_EPOCH,
            "attachments": self.attachments,
            "embeds": self.embeds,
            "stickers": self
                .stickers
                .iter()
                .map(|sticker| serde_json::json!({ "id": sticker.id.to_string(), "name": sticker.name }))
                .collect::<Vec<_>>(),
        })
        .to_string()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Output {
    content: Option<String>,
    accessories: Vec<String>,
    hide: bool,
    hide_media: bool,
    hide_stickers: bool,
    spans: Vec<SpanOutput>,
}

/// A styled stretch of an answer's text: `start` and `end` are byte
/// offsets into the text the renderer answered with (its `content`, or the
/// text it was given).
#[derive(Deserialize, Default)]
#[serde(default)]
struct SpanOutput {
    start: usize,
    end: usize,
    color: Option<String>,
    background: Option<String>,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
}

/// The most styled spans in one message.
const MAX_SPANS: usize = 256;

/// A styled span over the text so far.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    start: usize,
    end: usize,
    style: spans::Style,
}

/// A colour a renderer gave: absent, or one the host can draw.
fn span_color(text: Option<String>) -> Option<Option<spans::Color>> {
    match text {
        None => Some(None),
        Some(text) => spans::Color::parse(&text).map(Some),
    }
}

impl SpanOutput {
    /// The span over `text`, if it falls on characters and styles anything.
    fn span(self, text: &str) -> Option<Span> {
        let fits = self.start < self.end
            && self.end <= text.len()
            && text.is_char_boundary(self.start)
            && text.is_char_boundary(self.end);
        let style = spans::Style {
            color: span_color(self.color)?,
            background: span_color(self.background)?,
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            strikethrough: self.strikethrough,
        };
        (fits && !style.is_empty()).then_some(Span { start: self.start, end: self.end, style })
    }
}

/// `spans` over `before`, moved to where the text each covers is in
/// `after`, the place nearest where it was. A span whose text is gone is
/// dropped.
fn reanchor(spans: Vec<Span>, before: &str, after: &str) -> Vec<Span> {
    spans
        .into_iter()
        .filter_map(|span| {
            let covered = &before[span.start..span.end];
            let start = after
                .match_indices(covered)
                .map(|(at, _)| at)
                .min_by_key(|&at| at.abs_diff(span.start))?;
            Some(Span { start, end: start + covered.len(), ..span })
        })
        .collect()
}

/// A renderer's answer, if it is one the host draws.
fn parse_output(raw: &str) -> Option<Output> {
    serde_json::from_str::<Output>(raw).ok()
}

/// What every renderer together made of a message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Answer {
    /// The text to draw instead, with any accessories under it.
    text: Option<String>,
    hide: bool,
    /// Draw the message without its attachments and embeds.
    hide_media: bool,
    /// Draw the message without its stickers.
    hide_stickers: bool,
}

/// An accessory as one line of Discord's small text.
fn accessory_line(text: &str) -> Option<String> {
    let line: String = text
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect();
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let mut end = line.len().min(MAX_ACCESSORY);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("-# {}", &line[..end]))
}

/// Asks each renderer in turn, each given the text the one before it left.
fn combine(snapshot: &Snapshot, renderers: &[(bool, Arc<Renderer>)]) -> Answer {
    combine_drawing(snapshot, renderers, spans::installed())
}

/// [`combine`], marking styled spans in the text when they can be drawn.
fn combine_drawing(snapshot: &Snapshot, renderers: &[(bool, Arc<Renderer>)], draw_spans: bool) -> Answer {
    let mut content = snapshot.content.clone();
    let mut changed = false;
    let mut styled: Vec<Span> = Vec::new();
    let mut hide = false;
    let mut hide_media = false;
    let mut hide_stickers = false;
    let mut accessories = Vec::new();
    for (may_hide, render) in renderers {
        let json = snapshot.describe(&content);
        let Some(raw) = render(snapshot.channel, snapshot.id, snapshot.guild, &json) else { continue };
        let Some(output) = parse_output(&raw) else { continue };
        if let Some(text) = output.content
            && text != content
            && text.len() <= MAX_TEXT
        {
            styled = reanchor(styled, &content, &text);
            content = text;
            changed = true;
        }
        if draw_spans {
            for span in output.spans {
                if styled.len() < MAX_SPANS
                    && let Some(span) = span.span(&content)
                    && !styled.iter().any(|other| other.start < span.end && span.start < other.end)
                {
                    styled.push(span);
                }
            }
        }
        hide |= *may_hide && output.hide;
        hide_media |= output.hide_media;
        hide_stickers |= output.hide_stickers && !snapshot.stickers.is_empty();
        for accessory in output.accessories {
            if accessories.len() < MAX_ACCESSORIES
                && let Some(line) = accessory_line(&accessory)
            {
                accessories.push(line);
            }
        }
    }
    let text = (changed || !styled.is_empty() || !accessories.is_empty() || hide_media || hide_stickers).then(|| {
        let mut text = if styled.is_empty() {
            content
        } else {
            let styled: Vec<_> = styled.into_iter().map(|span| (span.start, span.end, span.style)).collect();
            spans::mark(&content, &styled)
        };
        for line in accessories {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&line);
        }
        text
    });
    Answer { text, hide, hide_media, hide_stickers }
}

// ---------------------------------------------------------------------------
// Answers by message

struct Entry {
    revision: u64,
    /// The epoch of the answer held, or of the question asked since.
    asked: u64,
    pending: bool,
    answer: Option<Arc<Answer>>,
    /// The rebuilt `Arc<Message>` and `Arc<PreparedMessage>` drawing
    /// `answer`'s text, kept for the life of Phoenix (see projection.rs).
    drawn: Option<(Arc<Answer>, projection::RebuiltRow)>,
    used: u64,
}

impl Entry {
    /// The message rebuilt with `answer` from the message at `msg`, the one
    /// its row is given now, if it is kept. A new message from Phoenix (a
    /// reaction) is rebuilt with the same answer: renderers are not asked
    /// again for what they already answered.
    fn drawn_from(&self, answer: &Arc<Answer>, msg: *const u8) -> Option<&projection::RebuiltRow> {
        self.drawn
            .as_ref()
            .filter(|(shown, row)| Arc::ptr_eq(shown, answer) && row.matches(msg))
            .map(|(_, row)| row)
    }
}

#[derive(Default)]
struct Cache {
    entries: HashMap<u64, Entry>,
    /// Messages whose rows must draw again, though Phoenix's message is
    /// unchanged.
    rebuild: HashSet<u64>,
    clock: u64,
}

impl Cache {
    fn make_room(&mut self) {
        if self.entries.len() < MAX_ENTRIES {
            return;
        }
        let mut finished: Vec<(u64, u64)> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.pending)
            .map(|(id, entry)| (entry.used, *id))
            .collect();
        finished.sort_unstable();
        for (_, id) in finished.into_iter().take(MAX_ENTRIES / 4) {
            self.entries.remove(&id);
        }
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

struct Job {
    snapshot: Snapshot,
    revision: u64,
    epoch: u64,
}

static QUEUE: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();

fn enqueue(job: Job) {
    let sender = QUEUE.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        for index in 0..WORKERS {
            let receiver = Arc::clone(&receiver);
            let _ = std::thread::Builder::new()
                .name(format!("protoncord-render-{index}"))
                .stack_size(256 * 1024)
                .spawn(move || work(&receiver));
        }
        Mutex::new(sender)
    });
    let _ = sender.lock().unwrap_or_else(PoisonError::into_inner).send(job);
}

fn work(receiver: &Mutex<mpsc::Receiver<Job>>) {
    loop {
        let job = match receiver.lock().unwrap_or_else(PoisonError::into_inner).recv() {
            Ok(job) => job,
            Err(_) => return,
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answer(job)));
    }
}

static CHANGED: AtomicUsize = AtomicUsize::new(0);
static HIDDEN: AtomicUsize = AtomicUsize::new(0);

/// A line for the first few changes and every hundredth after, so a
/// renderer that changes every message does not flood the log.
fn note(counter: &AtomicUsize, what: &str) {
    let count = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if count <= 3 || count.is_multiple_of(100) {
        log("render", "INFO", &format!("{what} ({count} so far)"));
    }
}

fn answer(job: Job) {
    let renderers: Vec<(bool, Arc<Renderer>)> = RENDERERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|entry| (entry.may_hide, Arc::clone(&entry.render)))
        .collect();
    let answer = combine(&job.snapshot, &renderers);
    let id = job.snapshot.id;
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(entry) = cache.entries.get_mut(&id) else { return };
    if entry.revision != job.revision || entry.asked != job.epoch {
        return; // a newer question is out
    }
    entry.pending = false;
    let default = Answer::default();
    let before = entry.answer.as_deref().unwrap_or(&default);
    let redraw = before.text != answer.text
        || before.hide_media != answer.hide_media
        || before.hide_stickers != answer.hide_stickers;
    let refilter = before.hide != answer.hide;
    let changed_text = answer.text.is_some();
    let hidden = answer.hide;
    entry.answer = Some(Arc::new(answer));
    if redraw {
        cache.rebuild.insert(id);
        REBUILDS.store(true, Ordering::Release);
    }
    drop(cache);
    if redraw {
        if changed_text {
            note(&CHANGED, "a plugin changed how a message is drawn");
        }
        window::refresh();
    }
    if refilter {
        if hidden {
            note(&HIDDEN, "a plugin hid a message");
        }
        blocked_messages::refilter();
    }
}

// ---------------------------------------------------------------------------
// Reading Phoenix's messages

fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
}

/// `(ptr, len)` of an `Arc<str>` stored at `at`, as a slice, if it looks sound.
///
/// # Safety
/// `at` must be readable for 16 bytes and, when the pointer is not null,
/// point at a live `Arc<str>`.
unsafe fn arc_str<'a>(at: *const u8, limit: usize) -> Option<&'a [u8]> {
    let [arc, len] = unsafe { at.cast::<[usize; 2]>().read() };
    if arc < 0x10000 || len > limit {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts((arc + 16) as *const u8, len) })
}

/// The ID and revision of the message at `msg`: what makes an answer
/// stale. Cheap enough for every draw.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message`.
pub(crate) unsafe fn identify(msg: *const u8) -> Option<(u64, u64)> {
    let layout = projection::message_layout();
    let id = unsafe { msg.add(layout.message_id).cast::<u64>().read() };
    let channel = unsafe { msg.add(layout.channel_id).cast::<u64>().read() };
    let author = unsafe { msg.add(layout.author).cast::<usize>().read() };
    if id == 0 || channel == 0 || author < 0x10000 {
        return None;
    }
    let content = unsafe { arc_str(msg.add(layout.content), MAX_TEXT) }.unwrap_or_default();
    // Secure Messaging draws its envelopes; renderers are never given them.
    if projection::looks_like_pcem(content) {
        return None;
    }
    let mut revision = fnv(0xcbf2_9ce4_8422_2325, content);
    for word in [
        u64::from(unsafe { msg.add(layout.flags).cast::<u32>().read() }),
        u64::from(unsafe { msg.add(layout.kind).read() }),
        unsafe { msg.add(layout.attachments + 0x10).cast::<u64>().read() },
        unsafe { msg.add(layout.embeds + 0x10).cast::<u64>().read() },
        unsafe { msg.add(layout.stickers + 0x10).cast::<u64>().read() },
        author as u64,
    ] {
        revision = fnv(revision, &word.to_le_bytes());
    }
    Some((id, revision))
}

/// The username and optional display name from the message itself.
///
/// # Safety
/// `msg` must be a live message with a valid author, as checked by
/// [`identify`] or [`projection::message_text`].
pub(crate) unsafe fn author_names(msg: *const u8) -> (String, Option<String>) {
    let layout = projection::message_layout();
    let user = unsafe { msg.add(layout.author).cast::<*const u8>().read() };
    let text = |bytes: Option<&[u8]>| bytes.map(|bytes| String::from_utf8_lossy(bytes).into_owned());
    let username = text(unsafe { arc_str(user.add(layout.user_name), 256) }).unwrap_or_default();
    let global_name = text(unsafe { arc_str(user.add(layout.user_global_name), 256) });
    (username, global_name)
}

/// # Safety
/// As [`identify`].
pub(crate) unsafe fn snapshot(msg: *const u8, id: u64) -> Option<Snapshot> {
    let layout = projection::message_layout();
    let channel = unsafe { msg.add(layout.channel_id).cast::<u64>().read() };
    let user = unsafe { msg.add(layout.author).cast::<*const u8>().read() };
    let content = unsafe { arc_str(msg.add(layout.content), MAX_TEXT) }
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned()).unwrap_or_default();
    let (username, global_name) = unsafe { author_names(msg) };
    let bot = blocked_messages::arc_user_bot_offset().is_some_and(|offset| unsafe { user.add(offset).read() } != 0);
    let count = |offset: usize| {
        let count = unsafe { msg.add(offset).cast::<usize>().read() };
        (count < 1000).then_some(count)
    };
    Some(Snapshot {
        id,
        channel,
        guild: 0,
        author: unsafe { user.add(layout.user_id).cast::<u64>().read() },
        username,
        global_name,
        bot,
        content,
        kind: unsafe { msg.add(layout.kind).read() },
        flags: unsafe { msg.add(layout.flags).cast::<u32>().read() },
        attachments: count(layout.attachments + 0x10)?,
        embeds: count(layout.embeds + 0x10)?,
        stickers: unsafe { stickers(msg) },
    })
}

/// The stickers of the message at `msg`, as far as they read soundly.
///
/// # Safety
/// As [`identify`].
pub(crate) unsafe fn stickers(msg: *const u8) -> Vec<Sticker> {
    let layout = projection::message_layout();
    let [capacity, pointer, length] = unsafe { msg.add(layout.stickers).cast::<[usize; 3]>().read() };
    if length == 0 || length > MAX_STICKERS || length > capacity || !menus::readable(pointer, length * STICKER_SIZE) {
        return Vec::new();
    }
    (0..length)
        .filter_map(|index| {
            let item = (pointer + index * STICKER_SIZE) as *const u8;
            // SAFETY: the element was checked readable above.
            let id = unsafe { item.add(STICKER_ID).cast::<u64>().read() };
            let [capacity, text, length] = unsafe { item.cast::<[usize; 3]>().read() };
            let name = if length <= capacity && length <= 64 && menus::readable(text, length) {
                // SAFETY: a String's pointer and length, checked readable.
                String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(text as *const u8, length) }).into_owned()
            } else {
                String::new()
            };
            (id != 0).then_some(Sticker { id, name })
        })
        .collect()
}

/// The answer for the message at `msg`, asking for one when there is none
/// for its revision and epoch. Called on Phoenix's UI thread.
///
/// # Safety
/// As [`identify`].
unsafe fn observe(msg: *const u8) -> Option<(u64, Option<Arc<Answer>>)> {
    let (id, revision) = unsafe { identify(msg)? };
    let epoch = EPOCH.load(Ordering::Acquire);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.clock += 1;
    let clock = cache.clock;
    let (ask, answer) = match cache.entries.get_mut(&id) {
        Some(entry) if entry.revision == revision => {
            entry.used = clock;
            let ask = entry.asked != epoch && !entry.pending;
            if ask {
                entry.asked = epoch;
                entry.pending = true;
            }
            (ask, entry.answer.clone())
        }
        _ => {
            cache.make_room();
            let drawn_before = cache.entries.get(&id).is_some_and(|entry| entry.drawn.is_some());
            cache.entries.insert(
                id,
                Entry { revision, asked: epoch, pending: true, answer: None, drawn: None, used: clock },
            );
            if drawn_before {
                cache.rebuild.insert(id);
                REBUILDS.store(true, Ordering::Release);
            }
            (true, None)
        }
    };
    drop(cache);
    if ask && let Some(snapshot) = unsafe { snapshot(msg, id) } {
        enqueue(Job { snapshot, revision, epoch });
    }
    Some((id, answer))
}

/// Whether a renderer hid the message at `msg`. Called while the timeline
/// is built, for every message in it.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message`.
pub(crate) unsafe fn hidden(msg: *const u8) -> bool {
    if !HIDING.load(Ordering::Acquire) || (msg as usize) < 0x10000 {
        return false;
    }
    std::panic::catch_unwind(|| unsafe { observe(msg) })
        .ok()
        .flatten()
        .and_then(|(_, answer)| answer)
        .is_some_and(|answer| answer.hide)
}

/// Whether a renderer's last answer for message `id` hides it, without
/// asking again. For a copy of a message, such as the one a reply embeds:
/// its revision may differ from the stored message's, and observing it
/// would replace that message's answer.
pub(crate) fn hidden_id(id: u64) -> bool {
    HIDING.load(Ordering::Acquire)
        && CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .get(&id)
            .and_then(|entry| entry.answer.as_ref())
            .is_some_and(|answer| answer.hide)
}

/// Whether the row of `this` must draw again though its message is
/// unchanged.
pub(crate) fn should_force_row(this: *const c_void) -> bool {
    if !REBUILDS.load(Ordering::Acquire) {
        return false;
    }
    let layout = projection::message_layout();
    let Some(id) = row_message(this).map(|msg| unsafe { msg.add(layout.message_id).cast::<u64>().read() }) else {
        return false;
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let removed = cache.rebuild.remove(&id);
    if cache.rebuild.is_empty() {
        REBUILDS.store(false, Ordering::Release);
    }
    removed
}

fn row_message(this: *const c_void) -> Option<*const u8> {
    projection::row_message(this)
}

/// Gives the row of `this` the message as renderers would have it drawn,
/// for the length of this draw. Returns the guard that puts Phoenix's own
/// back, if it swapped anything.
///
/// # Safety
/// The arguments are the row renderer's own, on Phoenix's UI thread.
pub(crate) unsafe fn prepare_row(
    this: *mut c_void,
    prepared: *mut c_void,
    row_ctx: *mut c_void,
    app_cx: usize,
    ops: projection::MessageOps,
) -> Option<projection::SwapGuard> {
    if !ACTIVE.load(Ordering::Acquire) || (prepared as usize) < 0x10000 {
        return None;
    }
    let msg = row_message(this)?;
    let (id, answer) = unsafe { observe(msg)? };
    let answer = answer?;
    let text = answer.text.as_deref()?;
    {
        let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(row) = cache.entries.get(&id).and_then(|entry| entry.drawn_from(&answer, msg)) {
            return unsafe { row.swap(this, prepared) };
        }
    }
    let layout = projection::message_layout();
    let channel = unsafe { msg.add(layout.channel_id).cast::<u64>().read() };
    let author =
        unsafe { msg.add(layout.author).cast::<*const u8>().read().add(layout.user_id).cast::<u64>().read() };
    let built = unsafe {
        projection::rebuild_with_text(
            ops,
            msg,
            row_ctx,
            app_cx,
            channel,
            id,
            author,
            text,
            projection::Leave { media: answer.hide_media, stickers: answer.hide_stickers },
        )?
    };
    let guard = unsafe { built.swap(this, prepared) };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(entry) = cache.entries.get_mut(&id) {
        entry.drawn = Some((Arc::clone(&answer), built));
    }
    guard
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(content: &str) -> Snapshot {
        Snapshot {
            id: 1_300_000_000_000_000_000,
            channel: 2,
            guild: 0,
            author: 3,
            username: "someone".into(),
            global_name: Some("Someone".into()),
            bot: false,
            content: content.into(),
            kind: 0,
            flags: 0,
            attachments: 0,
            embeds: 1,
            stickers: Vec::new(),
        }
    }

    fn renderer(answer: impl Fn(&serde_json::Value) -> Option<String> + Send + Sync + 'static) -> Arc<Renderer> {
        Arc::new(Box::new(move |_, _, _, json: &str| answer(&serde_json::from_str(json).unwrap())))
    }

    #[test]
    fn a_renderer_is_told_the_message() {
        let json: serde_json::Value = serde_json::from_str(&snapshot("hi").describe("hi")).unwrap();
        assert_eq!(json["id"], "1300000000000000000");
        assert_eq!(json["author"]["global_name"], "Someone");
        assert_eq!(json["guild_id"], serde_json::Value::Null);
        assert_eq!(json["embeds"], 1);
        assert_eq!(json["timestamp"], (1_300_000_000_000_000_000u64 >> 22) + DISCORD_EPOCH);
    }

    #[test]
    fn renderers_run_in_turn_and_accessories_go_under_the_text() {
        let upper = renderer(|json| {
            Some(serde_json::json!({ "content": json["content"].as_str()?.to_uppercase() }).to_string())
        });
        let note = renderer(|json| {
            Some(serde_json::json!({ "accessories": [format!("was {}", json["content"].as_str()?)] }).to_string())
        });
        let answer = combine(&snapshot("hi"), &[(false, upper), (false, note)]);
        assert_eq!(answer.text.as_deref(), Some("HI\n-# was HI"));
        assert!(!answer.hide);
    }

    #[test]
    fn only_a_renderer_allowed_to_hide_hides() {
        let hide = || renderer(|_| Some(r#"{"hide":true}"#.into()));
        assert!(!combine(&snapshot("x"), &[(false, hide())]).hide);
        let answer = combine(&snapshot("x"), &[(true, hide())]);
        assert!(answer.hide && answer.text.is_none());
    }

    #[test]
    fn hiding_media_draws_the_text_without_it() {
        let hide_media = renderer(|_| Some(r#"{"hide_media":true}"#.into()));
        let answer = combine(&snapshot("x"), &[(false, hide_media)]);
        assert!(answer.hide_media && !answer.hide);
        assert_eq!(answer.text.as_deref(), Some("x"));
    }

    #[test]
    fn a_renderer_is_told_the_stickers_and_may_leave_them_out() {
        let mut message = snapshot("");
        message.stickers = vec![Sticker { id: 7, name: "Wave".into() }];
        let json: serde_json::Value = serde_json::from_str(&message.describe("")).unwrap();
        assert_eq!(json["stickers"], serde_json::json!([{"id": "7", "name": "Wave"}]));
        let leave = || renderer(|_| Some(r#"{"hide_stickers":true,"accessories":["Blocked sticker"]}"#.into()));
        let answer = combine(&message, &[(false, leave())]);
        assert!(answer.hide_stickers && !answer.hide_media && !answer.hide);
        assert_eq!(answer.text.as_deref(), Some("-# Blocked sticker"));
        // A message without stickers has nothing to leave out.
        assert!(!combine(&snapshot("x"), &[(false, leave())]).hide_stickers);
    }

    #[test]
    fn stickers_are_read_from_the_message() {
        let name = String::from("Wave");
        let mut item = [0u8; STICKER_SIZE];
        item[..24].copy_from_slice(
            &[name.capacity(), name.as_ptr() as usize, name.len()].map(usize::to_le_bytes).concat(),
        );
        item[STICKER_ID..STICKER_ID + 8].copy_from_slice(&749_054_660_769_218_631u64.to_le_bytes());
        let layout = projection::message_layout();
        let mut message = vec![0u8; layout.message_size];
        message[layout.stickers..layout.stickers + 24]
            .copy_from_slice(&[1usize, item.as_ptr() as usize, 1].map(usize::to_le_bytes).concat());
        let read = unsafe { stickers(message.as_ptr()) };
        assert_eq!(read, vec![Sticker { id: 749_054_660_769_218_631, name: "Wave".into() }]);
        // Too many to be a message's stickers: nothing.
        message[layout.stickers + 16..layout.stickers + 24].copy_from_slice(&9usize.to_le_bytes());
        assert!(unsafe { stickers(message.as_ptr()) }.is_empty());
    }

    #[test]
    fn a_pass_or_a_malformed_answer_changes_nothing() {
        let none = renderer(|_| None);
        let junk = renderer(|_| Some("not json".into()));
        let same = renderer(|json| Some(serde_json::json!({ "content": json["content"] }).to_string()));
        assert_eq!(combine(&snapshot("x"), &[(true, none), (true, junk), (true, same)]), Answer::default());
    }

    #[test]
    fn accessories_are_single_short_lines() {
        assert_eq!(accessory_line(" a\nb ").as_deref(), Some("-# a b"));
        assert_eq!(accessory_line("\n"), None);
        assert_eq!(accessory_line(&"é".repeat(400)).unwrap().len(), 3 + MAX_ACCESSORY);
    }

    #[test]
    fn spans_are_marked_in_the_text_and_follow_later_changes() {
        let swatch = renderer(|json| {
            let content = json["content"].as_str()?;
            let at = content.find('#')?;
            Some(
                serde_json::json!({
                    "content": format!("{}■ {}", &content[..at], &content[at..]),
                    "spans": [{ "start": at, "end": at + '■'.len_utf8(), "color": "#ff8800" }],
                })
                .to_string(),
            )
        });
        let shout = renderer(|json| {
            Some(serde_json::json!({ "content": format!("look: {}", json["content"].as_str()?) }).to_string())
        });
        let link = renderer(|json| {
            let content = json["content"].as_str()?;
            let at = content.find("look")?;
            Some(serde_json::json!({ "spans": [{ "start": at, "end": at + 4, "underline": true, "color": "text-link" }] }).to_string())
        });
        let answer = combine_drawing(&snapshot("see #ff8800"), &[(false, swatch), (false, shout), (false, link)], true);
        let (plain, styled) = spans::drawn(answer.text.as_deref().unwrap());
        assert_eq!(plain, "look: see ■ #ff8800");
        assert_eq!(
            styled,
            vec![
                ("look".into(), spans::Style { underline: true, color: Some(spans::Color::Token("text-link".into())), ..spans::Style::default() }),
                ("■".into(), spans::Style { color: Some(spans::Color::Rgba(0xff88_00ff)), ..spans::Style::default() }),
            ]
        );
    }

    #[test]
    fn bad_spans_are_left_out() {
        let spans = |list: serde_json::Value| renderer(move |_| Some(serde_json::json!({ "spans": list }).to_string()));
        let bad = spans(serde_json::json!([
            { "start": 0, "end": 99, "bold": true },
            { "start": 1, "end": 2, "bold": true },
            { "start": 0, "end": 1 },
            { "start": 0, "end": 1, "color": "not a colour!" },
            { "start": 2, "end": 2, "bold": true },
        ]));
        assert_eq!(combine_drawing(&snapshot("é!"), &[(false, bad)], true), Answer::default());
        let overlapping = spans(serde_json::json!([
            { "start": 0, "end": 2, "bold": true },
            { "start": 1, "end": 3, "italic": true },
        ]));
        let answer = combine_drawing(&snapshot("abc"), &[(false, overlapping)], true);
        let (plain, styled) = spans::drawn(answer.text.as_deref().unwrap());
        assert_eq!(plain, "abc");
        assert_eq!(styled.len(), 1);
        // Where spans cannot be drawn, they change nothing.
        let one = spans(serde_json::json!([{ "start": 0, "end": 1, "bold": true }]));
        assert_eq!(combine_drawing(&snapshot("abc"), &[(false, one)], false), Answer::default());
    }

    #[test]
    fn the_revision_follows_the_text() {
        assert_ne!(fnv(1, b"a"), fnv(1, b"b"));
        assert_eq!(fnv(1, b"a"), fnv(1, b"a"));
    }

    #[test]
    fn a_rendered_row_is_rebuilt_with_the_same_answer_when_phoenix_gives_it_a_new_message() {
        let original = projection::TestMessage::new();
        let reacted = projection::TestMessage::new();
        let answer = Arc::new(Answer { text: Some("drawn".into()), ..Answer::default() });
        let mut entry = Entry {
            revision: 1,
            asked: 0,
            pending: false,
            answer: Some(Arc::clone(&answer)),
            drawn: Some((Arc::clone(&answer), original.rebuilt())),
            used: 0,
        };
        assert!(entry.drawn_from(&answer, original.ptr()).is_some());
        // A reaction: the copy has the old message's reactions.
        assert!(entry.drawn_from(&answer, reacted.ptr()).is_none());
        entry.drawn = Some((Arc::clone(&answer), reacted.rebuilt()));
        assert!(entry.drawn_from(&answer, reacted.ptr()).is_some());
        assert_eq!(original.weak(), 1);
        // A new answer is drawn rebuilt too.
        let other = Arc::new(Answer { text: Some("drawn".into()), ..Answer::default() });
        assert!(entry.drawn_from(&other, reacted.ptr()).is_none());
    }
}
