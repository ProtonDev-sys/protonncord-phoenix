//! Native message projection for Secure Messaging (decrypted text, native
//! attachments for images/videos/audio/files, and Discord link embeds) plus
//! shared row/equality hooks for translation.
//!
//! Never writes decrypted content to Phoenix's SQLite store. Instead, clones
//! `Arc<Message>` in memory using Phoenix's own `Message::clone`, populates
//! genuine `Vec<Attachment>`, `Vec<Embed>`, and `Arc<str>` via Phoenix's own
//! `serde_json` `Message` deserializer, swaps those fields, drops the temporary
//! `Message`, and swaps `this + 0x7c0` for the duration of `row`.
//!
//! The media viewer resolves a clicked attachment or embed against the
//! stored message rather than the row, so its content builder is handed the
//! same projection for the length of that one call.

use crate::{code, log, media, settings, sites::Site, unfurl, window};
use iced_x86::{Mnemonic, Register};
use protoncord_hook::{Image, Pattern};
use serde::Deserialize;
use serde_json::Value;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(crate) const MESSAGE_FIELDS_ANCHOR: &[u8] =
    b"Messagemembertimestampttsreactionsnoncewebhook_id";
pub(crate) const CONTENT_ID: &[u8] = b"\x10message-content-\xc0\x00";
/// The format template of the error logged when the media viewer is asked
/// for a message the store does not hold. The function that logs it calls
/// the viewer's content builder.
pub(crate) const VIEWER_NOT_CACHED: &[u8] = b"\x08message \xc0\x0e is not cached";
/// The source file of the content builder, as its panic locations name it.
const VIEWER_SOURCE: &[u8] = b"media_viewer.rs";

const LARGE_ENTRY: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8");
const MESSAGE_ARC: Pattern =
    Pattern::new("48 8B 85 B0 70 00 00 48 8B 80 C0 07 00 00 48 89 85 08 71 00 00");
const ROW_EQUALITY: Pattern = Pattern::new(
    "48 83 C1 08 48 8B 85 D0 72 00 00 48 8D 90 30 01 00 00 E8 ?? ?? ?? ?? 90 84 C0",
);
const EQUAL_PROLOGUE: Pattern = Pattern::new("56 57 48 83 EC 28 48 89 D6 48 89 CF E8");
const ARC_COPY_2A0: Pattern = Pattern::new("B9 A0 02 00 00 F3 A4");
const ARC_ALLOC_2B0: Pattern = Pattern::new("BA B0 02 00 00");
const SIZE_2A0: Pattern = Pattern::new("41 B8 A0 02 00 00");
const PREPARE_PAIR: Pattern = Pattern::new(
    "E8 ?? ?? ?? ?? 90 48 8B 8D ?? ?? 00 00 48 8B 95 ?? ?? 00 00 E8 ?? ?? ?? ?? 90 48 8D B5 ?? ?? 00 00 B9 58 08 00 00 4C 89 F7 F3 A4",
);
const ARC_COPY_858: Pattern = Pattern::new("B9 58 08 00 00 F3 A4");
const ARC_ALLOC_868: Pattern = Pattern::new("BA 68 08 00 00");

/// Field offsets inside Phoenix's `Message` struct (`sizeof == 0x2a0`) and
/// `PreparedMessage` struct (`sizeof == 0x858`).
const MESSAGE_SIZE: usize = 0x2a0;
const PREPARED_SIZE: usize = 0x858;
const OFF_ATTACHMENTS: usize = 0x90; // Vec<Attachment> (24 bytes)
const OFF_EMBEDS: usize = 0xa8; // Vec<Embed> (24 bytes)
const OFF_AUTHOR: usize = 0x1c0; // Arc<User> (8 bytes; user_id at +0x50)
pub(crate) const OFF_CONTENT: usize = 0x1c8; // Arc<str> (16 bytes: [arc_ptr, len])
const OFF_MESSAGE_ID: usize = 0x1d8; // u64
const OFF_CHANNEL_ID: usize = 0x1e0; // u64
pub(crate) const OFF_FLAGS: usize = 0x200; // u32
const OFF_ROW_ARC: usize = 0x7c0; // Arc<Message> inside row `this`
const OFF_PREP_MEDIA_PTR: usize = 0x130; // Vec<MediaItem>.ptr inside PreparedMessage
const OFF_PREP_MEDIA_LEN: usize = 0x138; // Vec<MediaItem>.len inside PreparedMessage

const MAX_TEXT: usize = protonncord_pcem::MAX_TEXT;
const MAX_CACHE: usize = 512;
const RETRY_SKIP_TTL: Duration = Duration::from_secs(4);

type Ptr = *mut c_void;
type RowFn =
    unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr, Ptr, f32, usize, usize, usize, Ptr, Ptr) -> Ptr;
type EqualFn = unsafe extern "C" fn(Ptr, Ptr) -> bool;
type ParseMessageFn = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;
type CloneMessageFn = unsafe extern "C" fn(*mut u8, *const u8);
type DropMessageFn = unsafe extern "C" fn(*mut u8);
type ArcNewFn = unsafe extern "C" fn(*mut u8) -> *mut u8;
type PrepareMessageFn = unsafe extern "C" fn(
    *mut u8,
    *const u8,
    u64,
    u64,
    *const u8,
    *const u8,
    u64,
) -> *mut u8;
type PostPrepareMediaFn = unsafe extern "C" fn(*mut u8, usize);
/// `fn(out, store, &Message, &source, &context) -> out`.
type ViewerFn = unsafe extern "C" fn(Ptr, Ptr, *const u8, Ptr, Ptr) -> Ptr;

pub(crate) struct Found {
    pub(crate) parse_message: Site,
    pub(crate) drop_message: Site,
    pub(crate) clone_message: Site,
    pub(crate) arc_message_new: Site,
    pub(crate) arc_prepared_new: Site,
}

pub(crate) struct Plan {
    row: usize,
    equal: usize,
    ops: Option<OpsAddrs>,
    /// Absent without projection. A failure leaves rows projecting and only
    /// the media viewer unable to open what they show.
    viewer: Option<Result<usize, String>>,
}

impl Plan {
    /// Whether the media viewer's content builder was found but is not the
    /// code this hook expects.
    pub(crate) fn viewer_failed(&self) -> bool {
        matches!(self.viewer, Some(Err(_)))
    }
}

struct OpsAddrs {
    parse_message: usize,
    drop_message: usize,
    clone_message: usize,
    arc_message_new: usize,
    prepare_message: usize,
    post_prepare_media: usize,
    arc_prepared_new: usize,
}

struct Hooks {
    row_orig: RowFn,
    equal_orig: EqualFn,
    ops: Option<MessageOps>,
}

static VIEWER_ORIG: OnceLock<ViewerFn> = OnceLock::new();
static VIEWER_STATUS: OnceLock<Result<(), String>> = OnceLock::new();

/// Whether decrypted media opens in Phoenix's media viewer, or why not.
/// `None` when projection itself is not installed.
pub(crate) fn viewer_status() -> Option<Result<(), String>> {
    VIEWER_STATUS.get().cloned()
}

#[derive(Clone, Copy)]
pub(crate) struct MessageOps {
    parse: ParseMessageFn,
    clone: CloneMessageFn,
    drop: DropMessageFn,
    arc_new: ArcNewFn,
    prepare: PrepareMessageFn,
    post_prepare: PostPrepareMediaFn,
    arc_prepared_new: ArcNewFn,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();
static PROJECTION_ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static FORCE_ROW: Cell<bool> = const { Cell::new(false) };
}

fn at(image: &Image, address: usize, pattern: Pattern) -> bool {
    image
        .read(address, pattern.span())
        .is_some_and(|bytes| pattern.matches(bytes))
}

fn has(image: &Image, function: usize, pattern: Pattern) -> bool {
    image
        .function_code(function)
        .is_some_and(|bytes| !pattern.find_in(bytes).is_empty())
}

fn unique(candidates: impl IntoIterator<Item = usize>, name: &str) -> Site {
    let mut list: Vec<usize> = candidates.into_iter().collect();
    list.sort_unstable();
    list.dedup();
    match list.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!("{name} was not found")),
        _ => Err(format!("{name} had {} candidates", list.len())),
    }
}

pub(crate) fn find_row(anchors: &settings::Anchors) -> Site {
    let image = anchors.image;
    unique(
        anchors
            .functions_loading(CONTENT_ID)
            .into_iter()
            .flat_map(|site| image.call_references(&[site]))
            .filter_map(|(_, at)| image.function(at).map(|(start, _)| start))
            .filter(|&site| has(image, site, MESSAGE_ARC)),
        "message row renderer",
    )
}

/// Whether `function` is the media viewer's content builder: it starts a
/// function in `media_viewer.rs`, and reads the message and channel IDs of
/// its third argument before it calls anything.
fn viewer_at(image: &Image, function: usize) -> bool {
    if image.function(function).is_none_or(|(start, _)| start != function) {
        return false;
    }
    if !code::names_source(image, function, VIEWER_SOURCE) {
        return false;
    }
    let Some(body) = code::function(image, function) else {
        return false;
    };
    let read: Vec<usize> = body
        .iter()
        .take_while(|instruction| instruction.mnemonic() != Mnemonic::Call)
        .filter_map(|instruction| code::displacement(instruction, Register::R8))
        .collect();
    read.contains(&OFF_MESSAGE_ID) && read.contains(&OFF_CHANNEL_ID)
}

/// The media viewer's content builder.
pub(crate) fn find_viewer(anchors: &settings::Anchors) -> Site {
    let image = anchors.image;
    unique(
        anchors
            .functions_loading(VIEWER_NOT_CACHED)
            .into_iter()
            .flat_map(|site| code::call_targets(image, site).unwrap_or_default())
            .filter(|&site| viewer_at(image, site)),
        "media viewer content builder",
    )
}

pub(crate) fn find(anchors: &settings::Anchors, row: Site) -> Found {
    let image = anchors.image;

    // 1. Locate `serde_json` Message wrapper (`0x7fc5cf0`) via `MESSAGE_FIELDS_ANCHOR` + `mov r8d, 0x2a0`.
    let deser_inner = unique(
        anchors
            .functions_loading(MESSAGE_FIELDS_ANCHOR)
            .into_iter()
            .filter(|&site| has(image, site, SIZE_2A0)),
        "message JSON deserializer wrapper",
    );

    // 2. Inside that wrapper, `Message::drop` is the unique callee of size > 1800 bytes.
    let drop_message = deser_inner.as_ref().map_err(Clone::clone).and_then(|&fn_addr| {
        let callees = code::call_targets(image, fn_addr).unwrap_or_default();
        unique(
            callees.into_iter().filter(|&target| {
                image
                    .function(target)
                    .is_some_and(|(s, e)| s == target && e - s > 1800)
            }),
            "Message::drop",
        )
    });

    // 3. Unique caller of `deser_inner` -> unique tiny (< 100 bytes) caller = `parse_message`.
    let parse_message = deser_inner.as_ref().map_err(Clone::clone).and_then(|&fn_addr| {
        let mid = unique(
            image
                .call_references(&[fn_addr])
                .into_iter()
                .filter_map(|(_, site)| image.function(site).map(|(s, _)| s)),
            "message JSON parse helper",
        )?;
        unique(
            image
                .call_references(&[mid])
                .into_iter()
                .filter_map(|(_, site)| image.function(site))
                .filter(|&(s, e)| e - s < 100)
                .map(|(s, _)| s),
            "parse_message",
        )
    });

    // 4. Inside `row`, `Message::clone` is the unique callee of size > 9000 bytes.
    let clone_message = row.as_ref().map_err(Clone::clone).and_then(|&row_fn| {
        let callees = code::call_targets(image, row_fn).unwrap_or_default();
        unique(
            callees.into_iter().filter(|&target| {
                image
                    .function(target)
                    .is_some_and(|(s, e)| s == target && e - s > 9000)
            }),
            "Message::clone",
        )
    });

    // 5. Callers of `Message::clone` call `Arc::<Message>::new` (< 160 bytes, copies 0x2a0 & allocs 0x2b0).
    let arc_message_new = clone_message.as_ref().map_err(Clone::clone).and_then(|&clone_fn| {
        let callers: Vec<usize> = image
            .call_references(&[clone_fn])
            .into_iter()
            .filter_map(|(_, site)| image.function(site).map(|(s, _)| s))
            .collect();
        for caller in callers {
            for callee in code::call_targets(image, caller).unwrap_or_default() {
                if let Some((s, e)) = image.function(callee)
                    && s == callee
                    && e - s < 160
                    && has(image, callee, ARC_COPY_2A0)
                    && has(image, callee, ARC_ALLOC_2B0)
                {
                    return Ok(callee);
                }
            }
        }
        Err("Arc::<Message>::new was not found".into())
    });

    // 6. `Arc::<PreparedMessage>::new` (< 160 bytes, copies 0x858 & allocs 0x868).
    let arc_prepared_new = unique(
        image
            .scan(ARC_COPY_858)
            .into_iter()
            .filter_map(|hit| image.function(hit))
            .filter(|&(s, e)| e - s < 160 && has(image, s, ARC_ALLOC_868))
            .map(|(s, _)| s),
        "Arc::<PreparedMessage>::new",
    );

    Found {
        parse_message,
        drop_message,
        clone_message,
        arc_message_new,
        arc_prepared_new,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan(
    image: &Image,
    row: &Site,
    parse_message: &Site,
    drop_message: &Site,
    clone_message: &Site,
    arc_message_new: &Site,
    arc_prepared_new: &Site,
    viewer: &Site,
    need_projection: bool,
) -> Result<Plan, String> {
    let row = row.clone()?;
    if !at(image, row, LARGE_ENTRY) || !has(image, row, MESSAGE_ARC) {
        return Err("message row ABI changed".into());
    }
    let body = image.function_code(row).ok_or("message row is missing")?;
    let sites = ROW_EQUALITY.find_in(body);
    let [offset] = sites.as_slice() else {
        return Err("message row cache comparison changed".into());
    };
    let equal = image
        .rel32(row + offset + 19)
        .ok_or("message row comparison is missing")?;
    if !at(image, equal, EQUAL_PROLOGUE) {
        return Err("message row comparison ABI changed".into());
    }
    let ops = if need_projection {
        let p = parse_message.clone()?;
        let d = drop_message.clone()?;
        let c = clone_message.clone()?;
        let a = arc_message_new.clone()?;
        let ap = arc_prepared_new.clone()?;
        let prep_sites = PREPARE_PAIR.find_in(body);
        let [prep_off] = prep_sites.as_slice() else {
            return Err("message row prepare pair changed".into());
        };
        let prepare_message = image
            .rel32(row + prep_off + 1)
            .ok_or("prepare_message target is missing")?;
        let post_prepare_media = image
            .rel32(row + prep_off + 21)
            .ok_or("post_prepare_media target is missing")?;
        if image.function(p).is_none_or(|(s, e)| s != p || e - s >= 100)
            || image.function(d).is_none_or(|(s, e)| s != d || e - s <= 1800)
            || image.function(c).is_none_or(|(s, e)| s != c || e - s <= 9000)
            || !has(image, a, ARC_COPY_2A0)
            || !has(image, a, ARC_ALLOC_2B0)
            || !has(image, ap, ARC_COPY_858)
            || !has(image, ap, ARC_ALLOC_868)
            || image
                .function(prepare_message)
                .is_none_or(|(s, _)| s != prepare_message)
            || image
                .function(post_prepare_media)
                .is_none_or(|(s, _)| s != post_prepare_media)
        {
            return Err("message projection helper ABI changed".into());
        }
        Some(OpsAddrs {
            parse_message: p,
            drop_message: d,
            clone_message: c,
            arc_message_new: a,
            prepare_message,
            post_prepare_media,
            arc_prepared_new: ap,
        })
    } else {
        None
    };
    let viewer = need_projection.then(|| {
        let site = viewer.clone()?;
        if viewer_at(image, site) {
            Ok(site)
        } else {
            Err("media viewer content builder changed".to_owned())
        }
    });
    Ok(Plan {
        row,
        equal,
        ops,
        viewer,
    })
}

/// Hooks `row` and `equal` once for both message projection and translation.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs these functions.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    let (row_orig, equal_orig) = unsafe {
        let row = protoncord_hook::hook(image, plan.row, row_detour as *const () as usize)?;
        let equal = protoncord_hook::hook::hook_with_scratch_rax(
            image,
            plan.equal,
            equal_detour as *const () as usize,
        )?;
        (
            std::mem::transmute::<usize, RowFn>(row),
            std::mem::transmute::<usize, EqualFn>(equal),
        )
    };
    let ops = plan.ops.map(|a| unsafe {
        MessageOps {
            parse: std::mem::transmute::<usize, ParseMessageFn>(a.parse_message),
            clone: std::mem::transmute::<usize, CloneMessageFn>(a.clone_message),
            drop: std::mem::transmute::<usize, DropMessageFn>(a.drop_message),
            arc_new: std::mem::transmute::<usize, ArcNewFn>(a.arc_message_new),
            prepare: std::mem::transmute::<usize, PrepareMessageFn>(a.prepare_message),
            post_prepare: std::mem::transmute::<usize, PostPrepareMediaFn>(a.post_prepare_media),
            arc_prepared_new: std::mem::transmute::<usize, ArcNewFn>(a.arc_prepared_new),
        }
    });
    if ops.is_some() {
        PROJECTION_ACTIVE.store(true, Ordering::Release);
    }
    HOOKS
        .set(Hooks {
            row_orig,
            equal_orig,
            ops,
        })
        .map_err(|_| "message row hook installed twice".to_owned())?;
    if let Some(viewer) = plan.viewer {
        let installed = viewer.and_then(|site| {
            // SAFETY: as for the row hook, nothing runs this function yet,
            // and `viewer_at` checked the function the trampoline continues.
            let orig = unsafe {
                let orig = protoncord_hook::hook(image, site, viewer_detour as *const () as usize)?;
                std::mem::transmute::<usize, ViewerFn>(orig)
            };
            VIEWER_ORIG
                .set(orig)
                .map_err(|_| "media viewer hook installed twice".to_owned())
        });
        let _ = VIEWER_STATUS.set(installed);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Projector callback registration (plugin -> host)

/// Given `(channel_id, message_id, author_id, envelope)`, returns JSON:
/// `{ "text": "...", "attachments": [...], "embed_urls": [...], "replace_attachments": bool }`.
pub(crate) type ProjectHandler =
    Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;

struct RegisteredProjector {
    generation: u64,
    project: ProjectHandler,
}

static PROJECTOR: RwLock<Option<RegisteredProjector>> = RwLock::new(None);

pub(crate) fn set_projector(
    generation: u64,
    active: impl FnOnce() -> bool,
    project: ProjectHandler,
) -> Result<(), String> {
    let mut slot = PROJECTOR.write().unwrap_or_else(PoisonError::into_inner);
    if !active() {
        return Err("plugin is stopping".into());
    }
    if slot
        .as_ref()
        .is_some_and(|current| current.generation != generation)
    {
        return Err("another plugin already projects encrypted messages".into());
    }
    *slot = Some(RegisteredProjector {
        generation,
        project,
    });
    drop(slot);
    // Clear any prior Skip entries so newly loaded plugin projects visible rows.
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.entries.clear();
    cache.rebuild_once.clear();
    drop(cache);
    window::refresh();
    Ok(())
}

pub(crate) fn revoke_generation(generation: u64) {
    let mut slot = PROJECTOR.write().unwrap_or_else(PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|current| current.generation == generation)
    {
        *slot = None;
    }
    drop(slot);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Cache {
        entries,
        rebuild_once,
        ..
    } = &mut *cache;
    let mut rebuild = false;
    entries.retain(|key, entry| {
        if entry.owner() == generation {
            rebuild = true;
            rebuild_once.insert(key.message);
            false
        } else {
            true
        }
    });
    drop(cache);
    media::revoke_generation(generation);
    unfurl::clear_cache();
    if rebuild {
        window::refresh();
    }
}

/// Invalidates cached projections (e.g. after verifying a peer) so visible
/// messages re-decrypt and project immediately.
pub(crate) fn invalidate_all() {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Cache {
        entries,
        rebuild_once,
        ..
    } = &mut *cache;
    for key in entries.keys() {
        rebuild_once.insert(key.message);
    }
    entries.clear();
    drop(cache);
    window::refresh();
}

/// Drops cached projections for `message` when its decrypted media bytes are
/// evicted from `media::CACHE`, preventing stale 404 loopback URLs from
/// leaving permanent grey boxes when the user scrolls back.
pub(crate) fn evict_message(message: u64) {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Cache {
        entries,
        rebuild_once,
        ..
    } = &mut *cache;
    let before = entries.len();
    entries.retain(|key, _| key.message != message);
    if entries.len() != before {
        rebuild_once.insert(message);
    }
}

// ---------------------------------------------------------------------------
// Projection cache & worker pools

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    channel: u64,
    message: u64,
    author: u64,
    digest: [u8; 32],
}

struct ReadyPayload {
    generation: u64,
    json_full: String,
    json_no_embeds: String,
    replace_attachments: bool,
    replace_embeds: bool,
    flags: u32,
}

enum Entry {
    Pending { generation: u64 },
    Skip { generation: u64, until: Instant },
    /// Phoenix's markdown hook already draws this text-only message exactly
    /// as projected, so the row renders unchanged.
    Native { generation: u64 },
    ReadyJson(ReadyPayload),
    Ready {
        generation: u64,
        arc_msg: usize,
        arc_prep: usize,
    },
}

impl Entry {
    fn owner(&self) -> u64 {
        match *self {
            Self::Pending { generation }
            | Self::Skip { generation, .. }
            | Self::Native { generation }
            | Self::Ready { generation, .. } => generation,
            Self::ReadyJson(ref p) => p.generation,
        }
    }
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    rebuild_once: HashSet<u64>,
    /// When each entry was last inserted or drawn, by `clock`.
    used: HashMap<Key, u64>,
    clock: u64,
}

impl Cache {
    fn touch(&mut self, key: Key) {
        self.clock += 1;
        self.used.insert(key, self.clock);
        if self.used.len() > 2 * MAX_CACHE {
            let entries = &self.entries;
            self.used.retain(|key, _| entries.contains_key(key));
        }
    }

    /// Inserts `entry`, first dropping the least recently drawn quarter of
    /// finished entries when full. Rows on screen keep their projections, so
    /// a long scroll never forces visible messages to project again.
    fn insert(&mut self, key: Key, entry: Entry) {
        if self.entries.len() >= MAX_CACHE && !self.entries.contains_key(&key) {
            let mut finished: Vec<(u64, Key)> = self
                .entries
                .iter()
                .filter(|(_, entry)| !matches!(entry, Entry::Pending { .. }))
                .map(|(key, _)| (self.used.get(key).copied().unwrap_or(0), *key))
                .collect();
            finished.sort_unstable_by_key(|&(used, _)| used);
            for (_, old) in finished.into_iter().take(MAX_CACHE / 4) {
                self.entries.remove(&old);
                self.used.remove(&old);
            }
        }
        self.entries.insert(key, entry);
        self.touch(key);
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

struct Job {
    generation: u64,
    key: Key,
    channel: u64,
    message: u64,
    author: u64,
    envelope: String,
    /// The projector already failed on this message and is being asked again.
    retry: bool,
}

struct UnfurlJob {
    generation: u64,
    key: Key,
    channel: u64,
    message: u64,
    author: u64,
    text: String,
    attachments: Vec<Value>,
    replace_attachments: bool,
    flags: u32,
    urls: Vec<String>,
}

const PROJECT_WORKERS: usize = 6;
const UNFURL_WORKERS: usize = 4;

static WORKER_TX: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
static UNFURL_TX: OnceLock<Mutex<mpsc::Sender<UnfurlJob>>> = OnceLock::new();

fn enqueue(job: Job) {
    let tx = WORKER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        for idx in 0..PROJECT_WORKERS {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("protoncord-project-{idx}"))
                .spawn(move || worker_loop(rx));
        }
        Mutex::new(tx)
    });
    if let Ok(sender) = tx.lock() {
        let _ = sender.send(job);
    }
}

fn enqueue_unfurl(job: UnfurlJob) {
    let tx = UNFURL_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<UnfurlJob>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        for idx in 0..UNFURL_WORKERS {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("protoncord-unfurl-{idx}"))
                .spawn(move || unfurl_loop(rx));
        }
        Mutex::new(tx)
    });
    if let Ok(sender) = tx.lock() {
        let _ = sender.send(job);
    }
}

#[derive(Deserialize)]
struct PluginProjection {
    text: String,
    #[serde(default)]
    attachments: Vec<Value>,
    #[serde(default)]
    embed_urls: Vec<String>,
    #[serde(default)]
    replace_attachments: bool,
    #[serde(default)]
    flags: u32,
    /// The text describes this row, not the envelope: it is drawn on the row
    /// alone and never becomes what the envelope shows anywhere else.
    #[serde(default)]
    row_only: bool,
}

/// The longest text a projection may put on a row. A message's own text is
/// far shorter; this bounds what a plugin can make the UI thread lay out.
const MAX_PROJECTED_TEXT: usize = 256 * 1024;

/// Reads a projector's answer. None if it is not a projection the host draws.
fn parse_projection(raw: &str) -> Option<PluginProjection> {
    serde_json::from_str::<PluginProjection>(raw)
        .ok()
        .filter(|projection| projection.text.len() <= MAX_PROJECTED_TEXT)
}

fn worker_loop(rx: std::sync::Arc<Mutex<mpsc::Receiver<Job>>>) {
    loop {
        let job = {
            let guard = rx.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| process_job(job)));
    }
}

fn unfurl_loop(rx: std::sync::Arc<Mutex<mpsc::Receiver<UnfurlJob>>>) {
    loop {
        let job = {
            let guard = rx.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| process_unfurl_job(job)));
    }
}

fn generation_active(generation: u64) -> bool {
    PROJECTOR
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|r| r.generation == generation)
}

#[allow(clippy::too_many_arguments)]
fn publish_ready(
    generation: u64,
    key: Key,
    channel: u64,
    message: u64,
    author: u64,
    text: &str,
    attachments: &[Value],
    embeds: &[Value],
    replace_attachments: bool,
    flags: u32,
) {
    if !generation_active(generation) {
        return;
    }
    let replace_embeds = !embeds.is_empty();
    let json_full =
        build_synthetic_message_json(channel, message, author, text, attachments, embeds);
    let json_no_embeds = if replace_embeds {
        build_synthetic_message_json(channel, message, author, text, attachments, &[])
    } else {
        String::new()
    };
    log(
        "projection",
        "INFO",
        &format!(
            "ready msg={message} att={} emb={} text_len={}",
            attachments.len(),
            embeds.len(),
            text.len(),
        ),
    );
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.insert(
        key,
        Entry::ReadyJson(ReadyPayload {
            generation,
            json_full,
            json_no_embeds,
            replace_attachments,
            replace_embeds,
            flags,
        }),
    );
    cache.rebuild_once.insert(message);
    drop(cache);
    window::refresh();
}

fn process_job(job: Job) {
    let raw = {
        let slot = PROJECTOR.read().unwrap_or_else(PoisonError::into_inner);
        let Some(reg) = slot.as_ref().filter(|r| r.generation == job.generation) else {
            return;
        };
        (reg.project)(job.channel, job.message, job.author, &job.envelope)
    };
    let Some(raw) = raw else {
        // A message the plugin cannot open is asked about again every few
        // seconds while its row is drawn; only the first answer is worth a line.
        if !job.retry {
            log(
                "projection",
                "WARN",
                &format!("projector returned None for msg {}", job.message),
            );
        }
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.insert(
            job.key,
            Entry::Skip {
                generation: job.generation,
                until: Instant::now() + RETRY_SKIP_TTL,
            },
        );
        return;
    };
    let Some(proj) = parse_projection(&raw) else {
        if !job.retry {
            log(
                "projection",
                "WARN",
                "plugin returned an invalid or oversized projection",
            );
        }
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.insert(
            job.key,
            Entry::Skip {
                generation: job.generation,
                until: Instant::now() + RETRY_SKIP_TTL,
            },
        );
        return;
    };
    if !generation_active(job.generation) {
        return;
    }

    // A row-only text is about this row. The reveal cache is keyed by the
    // envelope alone, so storing it there would put it on every other row
    // holding the same envelope, the original message included.
    if proj.row_only {
        publish_ready(
            job.generation,
            job.key,
            job.channel,
            job.message,
            job.author,
            &proj.text,
            &[],
            &[],
            false,
            0,
        );
        return;
    }

    let urls = if proj.embed_urls.is_empty() {
        unfurl::extract_urls(&proj.text)
    } else {
        proj.embed_urls
    };

    crate::reveal::set_projected(job.generation, &job.envelope, &proj.text);

    // A text-only message the markdown hook already drew as this exact
    // plaintext needs no rebuilt row: skipping it avoids a forced redraw and
    // a Message/PreparedMessage rebuild on the UI thread per message.
    if proj.attachments.is_empty()
        && !proj.replace_attachments
        && proj.flags == 0
        && urls.is_empty()
        && crate::reveal::shown_as(&job.envelope, &proj.text)
    {
        CACHE.lock().unwrap_or_else(PoisonError::into_inner).insert(
            job.key,
            Entry::Native {
                generation: job.generation,
            },
        );
        return;
    }

    // If all URLs are already cached (or there are none), publish once.
    // Otherwise publish decrypted text and attachments immediately so images
    // and videos never stall behind slow `/unfurler/embed-urls` retries, and
    // upgrade the row asynchronously once unfurling returns.
    if let Some(embeds) = unfurl::cached_embeds(&urls) {
        publish_ready(
            job.generation,
            job.key,
            job.channel,
            job.message,
            job.author,
            &proj.text,
            &proj.attachments,
            &embeds,
            proj.replace_attachments,
            proj.flags,
        );
        return;
    }

    publish_ready(
        job.generation,
        job.key,
        job.channel,
        job.message,
        job.author,
        &proj.text,
        &proj.attachments,
        &[],
        proj.replace_attachments,
        proj.flags,
    );
    enqueue_unfurl(UnfurlJob {
        generation: job.generation,
        key: job.key,
        channel: job.channel,
        message: job.message,
        author: job.author,
        text: proj.text,
        attachments: proj.attachments,
        replace_attachments: proj.replace_attachments,
        flags: proj.flags,
        urls,
    });
}

fn process_unfurl_job(job: UnfurlJob) {
    if !generation_active(job.generation) {
        return;
    }
    let embeds = unfurl::unfurl(&job.urls);
    if embeds.is_empty() || !generation_active(job.generation) {
        return;
    }
    publish_ready(
        job.generation,
        job.key,
        job.channel,
        job.message,
        job.author,
        &job.text,
        &job.attachments,
        &embeds,
        job.replace_attachments,
        job.flags,
    );
}

fn build_synthetic_message_json(
    channel: u64,
    message: u64,
    author: u64,
    content: &str,
    attachments: &[Value],
    embeds: &[Value],
) -> String {
    serde_json::json!({
        "id": message.to_string(),
        "type": 0,
        "content": content,
        "channel_id": channel.to_string(),
        "author": {
            "id": author.to_string(),
            "username": "user",
            "discriminator": "0",
            "avatar": Value::Null,
            "global_name": Value::Null,
        },
        "attachments": attachments,
        "embeds": embeds,
        "mentions": [],
        "mention_roles": [],
        "pinned": false,
        "mention_everyone": false,
        "tts": false,
        "timestamp": "2020-01-01T00:00:00.000000+00:00",
        "edited_timestamp": Value::Null,
        "flags": 0,
        "components": [],
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// UI-thread materialization & row swap

#[repr(C, align(16))]
struct MessageBuf([u8; MESSAGE_SIZE]);

#[repr(C, align(16))]
struct PreparedBuf([u8; PREPARED_SIZE]);

unsafe fn try_parse(ops: MessageOps, json: &str) -> Option<MessageBuf> {
    let mut buf = MessageBuf([0u8; MESSAGE_SIZE]);
    unsafe {
        (ops.parse)(buf.0.as_mut_ptr(), json.as_ptr(), json.len());
        let tag = *(buf.0.as_ptr().cast::<u64>());
        if tag == 2 {
            return None;
        }
    }
    Some(buf)
}

/// Clones `src_msg` (`*const Message`), swaps decrypted `content`, `attachments`,
/// and `embeds` from a freshly `parse_message`-deserialized dummy `Message`,
/// drops the dummy `Message`, builds a matching `Arc<PreparedMessage>` via
/// Phoenix's own `prepare_message` + `post_prepare_media`, and returns
/// `(arc_msg, arc_prep)`.
unsafe fn materialize(
    ops: MessageOps,
    src_msg: *const u8,
    row_ctx: Ptr,
    app_cx: usize,
    payload: &ReadyPayload,
) -> Option<(usize, usize)> {
    if (row_ctx as usize) < 0x10000 || app_cx < 0x10000 {
        return None;
    }
    let ctx_arc = unsafe { row_ctx.cast::<u8>().add(0x130).cast::<usize>().read() };
    if ctx_arc < 0x10000 {
        return None;
    }
    let (mut dummy, used_embeds) = match unsafe { try_parse(ops, &payload.json_full) } {
        Some(msg) => (msg, payload.replace_embeds),
        None if payload.replace_embeds && !payload.json_no_embeds.is_empty() => {
            log(
                "projection",
                "WARN",
                "Discord embed JSON did not parse in Phoenix; retrying without embeds",
            );
            (unsafe { try_parse(ops, &payload.json_no_embeds)? }, false)
        }
        None => {
            log("projection", "WARN", "synthetic Message JSON failed to parse");
            return None;
        }
    };
    let mut cloned = MessageBuf([0u8; MESSAGE_SIZE]);
    unsafe {
        (ops.clone)(cloned.0.as_mut_ptr(), src_msg);
        // Swap `content: Arc<str>` (16 bytes at +0x1c8).
        std::ptr::swap_nonoverlapping(
            cloned.0.as_mut_ptr().add(OFF_CONTENT),
            dummy.0.as_mut_ptr().add(OFF_CONTENT),
            16,
        );
        // Swap `attachments: Vec<Attachment>` (24 bytes at +0x90).
        if payload.replace_attachments {
            std::ptr::swap_nonoverlapping(
                cloned.0.as_mut_ptr().add(OFF_ATTACHMENTS),
                dummy.0.as_mut_ptr().add(OFF_ATTACHMENTS),
                24,
            );
        }
        // Swap `embeds: Vec<Embed>` (24 bytes at +0xa8).
        if used_embeds {
            std::ptr::swap_nonoverlapping(
                cloned.0.as_mut_ptr().add(OFF_EMBEDS),
                dummy.0.as_mut_ptr().add(OFF_EMBEDS),
                24,
            );
        }
        if payload.flags != 0 {
            let flags_ptr = cloned.0.as_mut_ptr().add(OFF_FLAGS).cast::<u32>();
            flags_ptr.write(flags_ptr.read() | payload.flags);
        }
        // Drop `dummy` (frees old ciphertext Arc<str>, old .pcaf Vec<Attachment>, old Vec<Embed>).
        (ops.drop)(dummy.0.as_mut_ptr());
        // Wrap `cloned` into a real Phoenix `Arc<Message>` (strong=1, weak=1).
        let arc_msg = (ops.arc_new)(cloned.0.as_mut_ptr());
        if arc_msg.is_null() {
            return None;
        }
        // Keep an extra strong reference so the cache's copy stays alive even
        // while Phoenix clones/drops references across frames and lightboxes.
        let strong_msg = &*(arc_msg as *const AtomicUsize);
        strong_msg.fetch_add(1, Ordering::Relaxed);

        // Build matching `PreparedMessage` (0x858 bytes) containing parsed
        // markdown AST, native MediaMosaic items, and native EmbedView items.
        let ctx_info = (ctx_arc + 0x10) as *const u8;
        let arg_r8 = ctx_info.cast::<u64>().read();
        let arg_r9 = ctx_info.add(8).cast::<u64>().read();
        let mut theme_cfg = [0u8; 32];
        std::ptr::copy_nonoverlapping(ctx_info.add(0x80), theme_cfg.as_mut_ptr(), 32);
        let client_ctx = (app_cx as *const u8).add(0x20);
        let ts = row_ctx.cast::<u8>().add(0x1a0).cast::<u64>().read();

        let mut prep = PreparedBuf([0u8; PREPARED_SIZE]);
        (ops.prepare)(
            prep.0.as_mut_ptr(),
            arc_msg.add(16),
            arg_r8,
            arg_r9,
            client_ctx,
            theme_cfg.as_ptr(),
            ts,
        );
        let media_ptr = prep.0.as_ptr().add(OFF_PREP_MEDIA_PTR).cast::<usize>().read();
        let media_len = prep.0.as_ptr().add(OFF_PREP_MEDIA_LEN).cast::<usize>().read();
        (ops.post_prepare)(media_ptr as *mut u8, media_len);

        let emb_prep_len = prep.0.as_ptr().add(0x1b0).cast::<usize>().read();
        let arc_prep = (ops.arc_prepared_new)(prep.0.as_mut_ptr());
        if arc_prep.is_null() {
            return None;
        }
        let strong_prep = &*(arc_prep as *const AtomicUsize);
        strong_prep.fetch_add(1, Ordering::Relaxed);

        log(
            "projection",
            "INFO",
            &format!("materialized media={media_len} emb={emb_prep_len}"),
        );
        Some((arc_msg as usize, arc_prep as usize))
    }
}

pub(crate) fn looks_like_pcem(bytes: &[u8]) -> bool {
    matches!(bytes.get(..6), Some(b"PCEM3:" | b"PCEM2:" | b"PCEM1:"))
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

pub(crate) struct SwapGuard {
    msg_slot: *mut usize,
    msg_orig: usize,
    prep_slot: *mut usize,
    prep_orig: usize,
}

impl SwapGuard {
    /// Gives the row of `this` the `Arc<Message>` and `Arc<PreparedMessage>`
    /// given, until the guard is dropped.
    ///
    /// # Safety
    /// `this` and `prepared` are the row renderer's own arguments, both
    /// holding live arcs, and the arcs given outlive the draw.
    pub(crate) unsafe fn swap(this: Ptr, prepared: Ptr, message: usize, prepared_message: usize) -> Self {
        let msg_slot = unsafe { this.cast::<u8>().add(OFF_ROW_ARC).cast::<usize>() };
        let prep_slot = prepared.cast::<usize>();
        let guard = Self {
            msg_slot,
            msg_orig: unsafe { msg_slot.read() },
            prep_slot,
            prep_orig: unsafe { prep_slot.read() },
        };
        unsafe {
            msg_slot.write(message);
            prep_slot.write(prepared_message);
        }
        guard
    }
}

/// The message at `src_msg` with `text` in place of its own, and its
/// attachments and embeds kept or, with `drop_media`, left out, as a new
/// `Arc<Message>` and its `Arc<PreparedMessage>`, both kept for the life of
/// Phoenix.
///
/// # Safety
/// As `materialize`, on Phoenix's UI thread inside the row renderer.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rebuild_with_text(
    ops: MessageOps,
    src_msg: *const u8,
    row_ctx: Ptr,
    app_cx: usize,
    channel: u64,
    message: u64,
    author: u64,
    text: &str,
    drop_media: bool,
) -> Option<(usize, usize)> {
    let payload = ReadyPayload {
        generation: 0,
        json_full: build_synthetic_message_json(channel, message, author, text, &[], &[]),
        json_no_embeds: String::new(),
        // The synthetic message has none: swapping its lists in leaves the
        // row without any.
        replace_attachments: drop_media,
        replace_embeds: drop_media,
        flags: 0,
    };
    unsafe { materialize(ops, src_msg, row_ctx, app_cx, &payload) }
}

impl Drop for SwapGuard {
    fn drop(&mut self) {
        unsafe {
            self.msg_slot.write(self.msg_orig);
            self.prep_slot.write(self.prep_orig);
        }
    }
}

/// The channel, ID, author and text of the Phoenix `Message` at `msg`, if it
/// has text and they look sound.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message` that outlives `'a`.
pub(crate) unsafe fn message_text<'a>(msg: *const u8) -> Option<(u64, u64, u64, &'a [u8])> {
    let [content_arc, content_len] = unsafe { msg.add(OFF_CONTENT).cast::<[usize; 2]>().read() };
    let author_arc = unsafe { msg.add(OFF_AUTHOR).cast::<usize>().read() };
    let message_id = unsafe { msg.add(OFF_MESSAGE_ID).cast::<u64>().read() };
    let channel_id = unsafe { msg.add(OFF_CHANNEL_ID).cast::<u64>().read() };
    if content_arc < 0x10000
        || !(1..=MAX_TEXT).contains(&content_len)
        || author_arc < 0x10000
        || message_id == 0
        || channel_id == 0
    {
        return None;
    }
    let author_id = unsafe { (author_arc as *const u8).add(0x50).cast::<u64>().read() };
    let content = unsafe { std::slice::from_raw_parts((content_arc + 16) as *const u8, content_len) };
    Some((channel_id, message_id, author_id, content))
}

/// The cache key of the envelope `msg` holds, the envelope itself, and the
/// registered projector's generation, if there are both.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message` that outlives `'a`.
unsafe fn envelope_key<'a>(msg: *const u8) -> Option<(Key, &'a [u8], u64)> {
    let [content_arc, content_len] = unsafe { msg.add(OFF_CONTENT).cast::<[usize; 2]>().read() };
    if content_arc < 0x10000 || !(24..=MAX_TEXT).contains(&content_len) {
        return None;
    }
    let content_bytes =
        unsafe { std::slice::from_raw_parts((content_arc + 16) as *const u8, content_len) };
    if !looks_like_pcem(content_bytes) {
        return None;
    }
    let generation = PROJECTOR
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()?
        .generation;
    let message_id = unsafe { msg.add(OFF_MESSAGE_ID).cast::<u64>().read() };
    let channel_id = unsafe { msg.add(OFF_CHANNEL_ID).cast::<u64>().read() };
    let author_arc = unsafe { msg.add(OFF_AUTHOR).cast::<usize>().read() };
    if author_arc < 0x10000 || message_id == 0 || channel_id == 0 {
        return None;
    }
    let author_id = unsafe { (author_arc as *const u8).add(0x50).cast::<u64>().read() };
    let key = Key {
        channel: channel_id,
        message: message_id,
        author: author_id,
        digest: sha256(content_bytes),
    };
    Some((key, content_bytes, generation))
}

unsafe fn prepare_row(
    this: Ptr,
    a: Ptr,
    row_ctx: Ptr,
    app_cx: usize,
    ops: MessageOps,
) -> (Option<SwapGuard>, bool) {
    if (a as usize) < 0x10000 {
        return (None, false);
    }
    let msg_slot = unsafe { this.cast::<u8>().add(OFF_ROW_ARC).cast::<usize>() };
    let msg_orig = unsafe { msg_slot.read() };
    let prep_slot = a.cast::<usize>();
    let prep_orig = unsafe { prep_slot.read() };
    if msg_orig < 0x10000 || prep_orig < 0x10000 {
        return (None, false);
    }
    let msg = (msg_orig + 16) as *const u8;
    let Some((key, content_bytes, generation)) = (unsafe { envelope_key(msg) }) else {
        return (None, false);
    };
    let (channel_id, message_id, author_id) = (key.channel, key.message, key.author);

    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let force_rebuild = cache.rebuild_once.remove(&message_id);
    if let Some(entry) = cache.entries.get(&key) {
        match entry {
            Entry::Ready {
                generation: g,
                arc_msg,
                arc_prep,
            } if *g == generation => {
                let (arc_msg, arc_prep) = (*arc_msg, *arc_prep);
                cache.touch(key);
                drop(cache);
                unsafe {
                    msg_slot.write(arc_msg);
                    prep_slot.write(arc_prep);
                }
                return (
                    Some(SwapGuard {
                        msg_slot,
                        msg_orig,
                        prep_slot,
                        prep_orig,
                    }),
                    force_rebuild,
                );
            }
            Entry::Pending { generation: g } if *g == generation => {
                return (None, force_rebuild);
            }
            Entry::Native { generation: g } if *g == generation => {
                cache.touch(key);
                return (None, force_rebuild);
            }
            Entry::Skip {
                generation: g,
                until,
            } if *g == generation && *until > Instant::now() => {
                return (None, force_rebuild);
            }
            Entry::ReadyJson(_) => {
                if let Some(Entry::ReadyJson(payload)) = cache.entries.remove(&key) {
                    drop(cache);
                    if payload.generation == generation
                        && let Some((arc_msg, arc_prep)) =
                            unsafe { materialize(ops, msg, row_ctx, app_cx, &payload) }
                    {
                        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                        cache.insert(
                            key,
                            Entry::Ready {
                                generation,
                                arc_msg,
                                arc_prep,
                            },
                        );
                        drop(cache);
                        unsafe {
                            msg_slot.write(arc_msg);
                            prep_slot.write(arc_prep);
                        }
                        return (
                            Some(SwapGuard {
                                msg_slot,
                                msg_orig,
                                prep_slot,
                                prep_orig,
                            }),
                            true,
                        );
                    }
                    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                    cache.insert(
                        key,
                        Entry::Skip {
                            generation,
                            until: Instant::now() + RETRY_SKIP_TTL,
                        },
                    );
                    return (None, force_rebuild);
                }
            }
            _ => {}
        }
    }
    let Ok(envelope) = std::str::from_utf8(content_bytes) else {
        return (None, force_rebuild);
    };
    let retry = matches!(
        cache.entries.get(&key),
        Some(Entry::Skip { generation: g, .. }) if *g == generation
    );
    cache.insert(key, Entry::Pending { generation });
    let envelope = envelope.to_owned();
    drop(cache);
    enqueue(Job {
        generation,
        key,
        channel: channel_id,
        message: message_id,
        author: author_id,
        envelope,
        retry,
    });
    (None, force_rebuild)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn row_detour(
    out: Ptr,
    this: Ptr,
    a: Ptr,
    b: Ptr,
    c: Ptr,
    d: f32,
    e: usize,
    f: usize,
    g: usize,
    h: Ptr,
    i: Ptr,
) -> Ptr {
    let hooks = HOOKS.get().expect("row hooks installed");
    let trans_force = crate::translation::should_force_row(this)
        || crate::blocked_messages::should_force_row(this)
        || crate::render::should_force_row(this);
    let (guard, proj_force) = if PROJECTION_ACTIVE.load(Ordering::Acquire) {
        if let Some(ops) = hooks.ops {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                prepare_row(this, a, c, f, ops)
            }))
            .unwrap_or((None, false))
        } else {
            (None, false)
        }
    } else {
        (None, false)
    };
    // A row Secure Messaging does not project may be drawn as renderers
    // have it.
    let guard = match (guard, hooks.ops) {
        (None, Some(ops)) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            crate::render::prepare_row(this, a, c, f, ops)
        }))
        .ok()
        .flatten(),
        (guard, _) => guard,
    };
    let force = trans_force || proj_force;
    let result = FORCE_ROW.with(|slot| {
        let prev = slot.replace(force);
        let res = unsafe { (hooks.row_orig)(out, this, a, b, c, d, e, f, g, h, i) };
        slot.set(prev);
        res
    });
    drop(guard);
    result
}

/// The projected `Message` standing in for the stored envelope `msg`, if
/// its row has been drawn projected.
unsafe fn projected_message(msg: *const u8) -> Option<*const u8> {
    if (msg as usize) < 0x10000 {
        return None;
    }
    let (key, _, generation) = unsafe { envelope_key(msg)? };
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    match cache.entries.get(&key)? {
        Entry::Ready {
            generation: owner,
            arc_msg,
            ..
        } if *owner == generation => Some((*arc_msg + 16) as *const u8),
        _ => None,
    }
}

/// The media viewer builds what it shows from the stored message, which for
/// a projected row is still the envelope: it has none of the attachments and
/// embeds the row drew, so the viewer would refuse the click and Phoenix
/// would hand the media's address to the system browser instead. Give the
/// builder the projection for this one call. The store keeps the envelope.
unsafe extern "C" fn viewer_detour(
    out: Ptr,
    store: Ptr,
    msg: *const u8,
    source: Ptr,
    context: Ptr,
) -> Ptr {
    let orig = *VIEWER_ORIG.get().expect("viewer hook installed");
    let shown = if PROJECTION_ACTIVE.load(Ordering::Acquire) {
        std::panic::catch_unwind(|| unsafe { projected_message(msg) })
            .ok()
            .flatten()
            .unwrap_or(msg)
    } else {
        msg
    };
    unsafe { orig(out, store, shown, source, context) }
}

unsafe extern "C" fn equal_detour(left: Ptr, right: Ptr) -> bool {
    !FORCE_ROW.with(Cell::get)
        && unsafe { (HOOKS.get().expect("equal hook installed").equal_orig)(left, right) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(message: u64) -> Key {
        Key {
            channel: 1,
            message,
            author: 2,
            digest: [0; 32],
        }
    }

    #[test]
    fn full_cache_drops_least_recently_drawn_and_keeps_pending() {
        let mut cache = Cache::default();
        cache.insert(key(0), Entry::Pending { generation: 1 });
        for message in 1..MAX_CACHE as u64 {
            cache.insert(key(message), Entry::Native { generation: 1 });
        }
        // Drawn again: on screen, so it outlives older entries.
        cache.touch(key(1));
        cache.insert(key(MAX_CACHE as u64), Entry::Native { generation: 1 });
        assert_eq!(cache.entries.len(), MAX_CACHE + 1 - MAX_CACHE / 4);
        assert!(cache.entries.contains_key(&key(0)));
        assert!(cache.entries.contains_key(&key(1)));
        assert!(!cache.entries.contains_key(&key(2)));
        assert!(cache.entries.contains_key(&key(MAX_CACHE as u64)));
        assert!(cache.used.len() <= cache.entries.len());
    }

    #[test]
    fn a_projection_is_for_the_envelope_unless_it_says_row_only() {
        let whole = parse_projection(r#"{"text":"hi"}"#).unwrap();
        assert!(!whole.row_only);
        assert!(whole.attachments.is_empty() && !whole.replace_attachments);
        let row = parse_projection(r#"{"text":"not shown","row_only":true}"#).unwrap();
        assert!(row.row_only);
        assert!(parse_projection(r#"{"row_only":true}"#).is_none());
        assert!(parse_projection("not json").is_none());
    }

    #[test]
    fn an_oversized_projection_is_refused() {
        let fits = serde_json::json!({ "text": "a".repeat(MAX_PROJECTED_TEXT) }).to_string();
        assert!(parse_projection(&fits).is_some());
        let over = serde_json::json!({ "text": "a".repeat(MAX_PROJECTED_TEXT + 1) }).to_string();
        assert!(parse_projection(&over).is_none());
    }
}
