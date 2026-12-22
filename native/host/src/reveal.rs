//! Shows decrypted messages in Phoenix by replacing, in its memory, the text
//! of known Secure Messaging envelopes with their plaintext.
//!
//! The encrypting plugin decrypts messages with their sender and
//! conversation known, and registers each envelope's plaintext here. Phoenix
//! keeps message text in many places (its message store, replies, search,
//! notifications), so rather than hook each, the host finds every copy of a
//! registered envelope's exact text in Phoenix's heap and overwrites it in
//! place with plaintext padded to the same byte length. Match an entire
//! canonical PCEM string by prefix, length and hash. The registry keeps
//! only short prefixes and hashes, so a scan cannot match a stored copy
//! of an envelope. JSON-escaped transport text is outside these matches.

use crate::{code, composer, log, projection, send, settings::Anchors, sites::Site, window};
use aho_corasick::AhoCorasick;
use iced_x86::{Mnemonic, OpKind, Register};
use protoncord_hook::{Detour, Image, hook::Function};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ffi::c_void,
    sync::{
        Condvar, LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory},
    Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READWRITE, VirtualQuery,
    },
    Threading::GetCurrentProcess,
};

pub(crate) const MD_REFUSED: &[u8] = b"discord-markdown refused message content";

const MAX_TEXT: usize = protonncord_pcem::MAX_TEXT;
const CHUNK: usize = 1 << 20;
/// Most envelopes remembered; the oldest go first.
const MAX_ENTRIES: usize = 4_096;

/// Bytes of a PCEM string's start used to find its copies.
const PREFIX: usize = 24;

type ParseMarkdownFn =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, *const c_void) -> *mut c_void;
/// Fallback (`rules`) parser: takes 4 register args plus 2 stack args in
/// Phoenix 2.0.100863 (`stats_ptr` and `flags` passed at `[rsp+0x20..0x28]`),
/// 3 in 2.0.101321 and 2.0.101652 (a word the primary parser passes as 0,
/// then a flag byte) and 4 in 2.0.101989, where that word became two (the
/// primary parser stores 16 zero bytes) and the flag byte moved to the
/// fourth. The detour passes on 4 either way: a build taking fewer reads
/// none of the slots past its own.
type OldMarkdownFn = unsafe extern "C" fn(
    *mut c_void,
    *const u8,
    usize,
    *const c_void,
    usize,
    usize,
    usize,
    usize,
) -> *mut c_void;
/// How many arguments each detour passes on: as many as its type has.
const PARSE_MD_ARGUMENTS: usize = <ParseMarkdownFn as Function>::ARGUMENTS;
const OLD_MD_ARGUMENTS: usize = <OldMarkdownFn as Function>::ARGUMENTS;

pub(crate) type DecryptHandler = Box<dyn Fn(u64, &str) -> Option<String> + Send + Sync>;

struct RegisteredDecryptor {
    generation: u64,
    decrypt: DecryptHandler,
}

static DECRYPTOR: RwLock<Option<RegisteredDecryptor>> = RwLock::new(None);
static PARSE_MD_ORIG: OnceLock<ParseMarkdownFn> = OnceLock::new();
static OLD_MD_ORIG: OnceLock<OldMarkdownFn> = OnceLock::new();
static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);

struct CachedText {
    owner: u64,
    text: zeroize::Zeroizing<String>,
}

impl CachedText {
    fn new(owner: u64, text: String) -> Self {
        Self {
            owner,
            text: zeroize::Zeroizing::new(text),
        }
    }
}

/// Fast O(1) lookup table used by the markdown parser detours.
static FAST_CACHE: LazyLock<RwLock<HashMap<[u8; 32], CachedText>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

pub(crate) fn set_decryptor(
    generation: u64,
    active: impl FnOnce() -> bool,
    decrypt: DecryptHandler,
) -> Result<(), String> {
    let mut slot = DECRYPTOR.write().unwrap_or_else(PoisonError::into_inner);
    if !active() {
        return Err("plugin is stopping".into());
    }
    if slot
        .as_ref()
        .is_some_and(|current| current.generation != generation)
    {
        return Err("another plugin already decrypts messages".into());
    }
    *slot = Some(RegisteredDecryptor {
        generation,
        decrypt,
    });
    Ok(())
}

pub(crate) fn revoke_generation(generation: u64) {
    let mut slot = DECRYPTOR.write().unwrap_or_else(PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|current| current.generation == generation)
    {
        *slot = None;
    }
    let mut cache = FAST_CACHE.write().unwrap_or_else(PoisonError::into_inner);
    cache.retain(|_, entry| entry.owner != generation);
    if cache.is_empty() {
        cache.shrink_to_fit();
    }
    let mut rendered = RENDERED.lock().unwrap_or_else(PoisonError::into_inner);
    rendered.clear();
    rendered.shrink_to_fit();
    drop(rendered);
    let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
    late.retain(|_, entry| entry.owner != generation);
    ANY_LATE.store(!late.is_empty(), Ordering::Release);
    drop(late);
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let State {
        replacements,
        order,
        due,
    } = &mut *state;
    replacements.retain(|_, entry| entry.owner != generation);
    order.retain(|(digest, _, _)| replacements.contains_key(digest));
    if replacements.is_empty() {
        order.shrink_to_fit();
        due.clear();
        due.shrink_to_fit();
    }
}

pub(crate) struct Plan {
    parse_md: usize,
    old_md: usize,
}

fn unique(mut found: Vec<usize>, what: &str) -> Site {
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        [] => Err(format!("this Phoenix build has no known {what}")),
        _ => Err(format!("{what}: {} candidates", found.len())),
    }
}

/// Locates Phoenix's primary (`discord-markdown`) and fallback (`rules`)
/// message markdown parsers. Both share the 4-argument Win64 ABI
/// `(sret, content_ptr, content_len, opts) -> sret`.
pub(crate) fn find_markdown(anchors: &Anchors) -> (Site, Site) {
    let parse_md = unique(
        anchors.functions_loading(MD_REFUSED),
        "message markdown parser",
    );
    let old_md = parse_md
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|&parse| unique(fallbacks(anchors.image, parse), "fallback message markdown parser"));
    (parse_md, old_md)
}

/// The calls in `parse` that hand all four of its own arguments on
/// unchanged: falling back to the `rules` parser when `discord-markdown`
/// is off or refuses the content.
fn fallbacks(image: &Image, parse: usize) -> Vec<usize> {
    let Some(body) = code::function(image, parse) else {
        return Vec::new();
    };
    const ARGS: [Register; 4] = [Register::RCX, Register::RDX, Register::R8, Register::R9];
    body.iter()
        .enumerate()
        .filter(|(_, ins)| ins.mnemonic() == Mnemonic::Call && ins.op0_kind() == OpKind::NearBranch64)
        .filter(|&(index, _)| {
            ARGS.iter()
                .all(|&arg| code::argument_in(&body, index, arg) == Some(arg))
        })
        .map(|(_, ins)| ins.near_branch64() as usize)
        .filter(|&target| target != parse && image.function(target).map(|(start, _)| start) == Some(target))
        .collect()
}

pub(crate) fn plan(image: &Image, parse_md: &Site, old_md: &Site) -> Result<Plan, String> {
    let parse_md = parse_md.clone()?;
    let old_md = old_md.clone()?;
    if image.function(parse_md).map(|(s, _)| s) != Some(parse_md)
        || code::loads_text(image, parse_md, MD_REFUSED).is_none()
    {
        return Err("message markdown parser changed".into());
    }
    if image.function(old_md).map(|(s, _)| s) != Some(old_md)
        || fallbacks(image, parse_md) != [old_md]
    {
        return Err("fallback message markdown parser changed".into());
    }
    // The hooks are refused when a parser takes more than its detour passes
    // on; say so here, where the offline checks see it, not first at startup.
    for (name, function, passes) in [
        ("message markdown parser", parse_md, PARSE_MD_ARGUMENTS),
        ("fallback message markdown parser", old_md, OLD_MD_ARGUMENTS),
    ] {
        if let Some(takes) = protoncord_hook::arguments::arguments(image, function)
            && takes > passes
        {
            return Err(format!("the {name} takes {takes} arguments, its detour passes on {passes}"));
        }
    }
    Ok(Plan { parse_md, old_md })
}

/// Hooks both message markdown parsers so PCEM envelopes decrypt synchronously
/// into native markdown before Phoenix ever parses or caches ciphertext.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs these functions.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: forwarded from caller; both targets verified to take the same
    // first 4 arguments. Each original is kept as soon as its hook is in, so
    // that a detour never runs without it; startup takes both hooks out
    // again if the second fails.
    unsafe {
        let parse_tramp =
            protoncord_hook::hook(image, plan.parse_md, Detour::of(parse_md_detour as ParseMarkdownFn))?;
        let _ = PARSE_MD_ORIG.set(std::mem::transmute::<usize, ParseMarkdownFn>(parse_tramp));
        let old_tramp =
            protoncord_hook::hook(image, plan.old_md, Detour::of(old_md_detour as OldMarkdownFn))?;
        let _ = OLD_MD_ORIG.set(std::mem::transmute::<usize, OldMarkdownFn>(old_tramp));
    }
    HOOKS_INSTALLED.store(true, Ordering::Release);
    Ok(())
}

fn looks_like_pcem_prefix(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(..6),
        Some(b"PCEM3:" | b"PCEM2:" | b"PCEM1:" | b"PCEK1:")
    )
}

/// What the markdown parsers drew for each envelope: the SHA-256 of the
/// plaintext, or `None` once any parse showed ciphertext or two parses
/// disagreed. Lets the row projection skip messages Phoenix already shows
/// exactly as projected. Holds digests only.
static RENDERED: LazyLock<Mutex<HashMap<[u8; 32], Option<[u8; 32]>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn note_rendered(envelope: [u8; 32], plaintext: Option<&str>) {
    let shown = plaintext.map(|text| key(text.as_bytes()));
    let mut rendered = RENDERED.lock().unwrap_or_else(PoisonError::into_inner);
    if rendered.len() >= MAX_ENTRIES && !rendered.contains_key(&envelope) {
        rendered.clear();
    }
    rendered
        .entry(envelope)
        .and_modify(|seen| {
            if *seen != shown {
                *seen = None;
            }
        })
        .or_insert(shown);
}

/// Whether every markdown parse of `envelope` so far drew exactly `text`.
pub(crate) fn shown_as(envelope: &str, text: &str) -> bool {
    let expected = key(text.as_bytes());
    RENDERED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key(envelope.as_bytes()))
        .is_some_and(|seen| *seen == Some(expected))
}

fn resolve_for_render(bytes: &[u8]) -> Option<String> {
    let digest = key(bytes);
    let shown = resolve_digest(digest, bytes);
    note_rendered(digest, shown.as_deref());
    shown
}

fn resolve_digest(digest: [u8; 32], bytes: &[u8]) -> Option<String> {
    if let Some(hit) = FAST_CACHE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&digest)
        .map(|entry| entry.text.to_string())
    {
        return Some(hit);
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let channel_hint = composer::last_channel();
    // Keep revocation ordered after both the callback and the cache insertion.
    let slot = DECRYPTOR.read().unwrap_or_else(PoisonError::into_inner);
    let registered = slot.as_ref()?;
    if let Some(plaintext) = (registered.decrypt)(channel_hint, text) {
        let mut cache = FAST_CACHE.write().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_ENTRIES {
            cache.clear();
        }
        cache.insert(
            digest,
            CachedText::new(registered.generation, plaintext.clone()),
        );
        return Some(plaintext);
    }
    None
}


/// The decrypting plugin's label for `bytes`, an envelope: never the
/// plaintext a projection opened it as.
pub(crate) fn label(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let slot = DECRYPTOR.read().unwrap_or_else(PoisonError::into_inner);
    (slot.as_ref()?.decrypt)(composer::last_channel(), text)
}

fn maybe_decrypt(ptr: *const u8, len: usize) -> Option<String> {
    if !ptr.is_null() && (24..=MAX_TEXT).contains(&len) {
        // SAFETY: Phoenix passes a valid UTF-8 `&str` slice `(ptr, len)` for this call.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        if looks_like_pcem_prefix(bytes) {
            // A reply's header quoting this envelope shows it opened only
            // as the message it quotes. What the header draws is not the
            // row's own text, so it is not noted as rendered.
            return std::panic::catch_unwind(|| crate::replies::quoted_text(bytes).or_else(|| resolve_for_render(bytes)))
                .ok()
                .flatten();
        }
    }
    None
}

unsafe extern "C" fn parse_md_detour(
    out: *mut c_void,
    ptr: *const u8,
    len: usize,
    opts: *const c_void,
) -> *mut c_void {
    let Some(orig) = PARSE_MD_ORIG.get().copied() else {
        return out;
    };
    if let Some(plaintext) = maybe_decrypt(ptr, len) {
        // SAFETY: `plaintext` stays alive across `orig`, which produces owned AST nodes.
        return unsafe { orig(out, plaintext.as_ptr(), plaintext.len(), opts) };
    }
    // SAFETY: forwards original arguments unchanged.
    unsafe { orig(out, ptr, len, opts) }
}

unsafe extern "C" fn old_md_detour(
    out: *mut c_void,
    ptr: *const u8,
    len: usize,
    opts: *const c_void,
    arg5: usize,
    arg6: usize,
    arg7: usize,
    arg8: usize,
) -> *mut c_void {
    let Some(orig) = OLD_MD_ORIG.get().copied() else {
        return out;
    };
    if let Some(plaintext) = maybe_decrypt(ptr, len) {
        // SAFETY: `plaintext` stays alive across `orig`, forwarding stack args unchanged.
        return unsafe { orig(out, plaintext.as_ptr(), plaintext.len(), opts, arg5, arg6, arg7, arg8) };
    }
    // SAFETY: forwards every original argument unchanged: 6 before
    // 2.0.101321, 7 until 2.0.101989, 8 since.
    unsafe { orig(out, ptr, len, opts, arg5, arg6, arg7, arg8) }
}

struct State {
    /// Plaintext by the SHA-256 of an entire PCEM string.
    replacements: BTreeMap<[u8; 32], CachedText>,
    order: VecDeque<([u8; 32], [u8; PREFIX], usize)>,
    /// When the next scans are due.
    due: Vec<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State {
    replacements: BTreeMap::new(),
    order: VecDeque::new(),
    due: Vec::new(),
});
static WAKE: Condvar = Condvar::new();
static STARTED: OnceLock<()> = OnceLock::new();

fn key(text: &[u8]) -> [u8; 32] {
    Sha256::digest(text).into()
}

/// The bytes that replace `envelope`: the plaintext, cut to fit at a
/// character boundary, then spaces to the envelope's length.
fn replacement(envelope_len: usize, plaintext: &str) -> Vec<u8> {
    let mut text = plaintext.replace(['\r'], "");
    if text.len() > envelope_len {
        let mut end = envelope_len.saturating_sub(3);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
        while text.len() > envelope_len {
            text.pop();
        }
    }
    // Pad with word joiners: no width and no line breaks, so the message
    // takes the room of its plaintext, not of its ciphertext. The last one
    // or two bytes, which no three-byte character fits, are spaces.
    let mut bytes = text.into_bytes();
    while envelope_len - bytes.len() >= 3 {
        bytes.extend_from_slice("\u{2060}".as_bytes());
    }
    bytes.resize(envelope_len, b' ');
    bytes
}

/// Returns true when a newly registered replacement needs a display update.
fn cache_reveal(
    owner: u64,
    active: impl FnOnce() -> bool,
    envelope: &str,
    plaintext: &str,
) -> bool {
    if !send::looks_encrypted(envelope) {
        return false;
    }
    let Some(prefix) = envelope.as_bytes().get(..PREFIX) else {
        return false;
    };
    let digest = key(envelope.as_bytes());
    let mut cache = FAST_CACHE.write().unwrap_or_else(PoisonError::into_inner);
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if !active() {
        return false;
    }
    match cache.get_mut(&digest) {
        None => {
            if cache.len() >= MAX_ENTRIES {
                cache.clear();
            }
            cache.insert(digest, CachedText::new(owner, plaintext.to_owned()));
        }
        Some(existing) if existing.text.is_empty() && !plaintext.is_empty() => {
            *existing = CachedText::new(owner, plaintext.to_owned());
        }
        Some(_) => {}
    }
    drop(cache);
    // The first non-empty plaintext registered for an envelope stays: the
    // sender's own label must not give way to what a later fetch makes of it,
    // while an empty placeholder (such as a chunk awaiting reassembly) may be
    // upgraded to the decrypted text.
    match state.replacements.get_mut(&digest) {
        None => {
            state
                .replacements
                .insert(digest, CachedText::new(owner, plaintext.to_owned()));
            state
                .order
                .push_back((digest, prefix.try_into().unwrap(), envelope.len()));
            if state.order.len() > MAX_ENTRIES {
                let (oldest, _, _) = state.order.pop_front().unwrap();
                state.replacements.remove(&oldest);
            }
        }
        Some(existing) if existing.text.is_empty() && !plaintext.is_empty() => {
            *existing = CachedText::new(owner, plaintext.to_owned());
        }
        Some(_) => return false,
    }
    true
}

pub(crate) fn add(owner: u64, active: impl FnOnce() -> bool, envelope: &str, plaintext: &str) {
    if !cache_reveal(owner, active, envelope, plaintext) {
        return;
    }
    if HOOKS_INSTALLED.load(Ordering::Acquire) {
        // A parse from now on draws the plaintext. A row Phoenix already
        // parsed keeps what it drew, so it is drawn again from a message
        // rebuilt with the plaintext.
        let closed = RENDERED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key(envelope.as_bytes()))
            == Some(&None);
        let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
        if mark_late(&mut late, closed, owner, envelope, plaintext) {
            ANY_LATE.store(true, Ordering::Release);
        }
        drop(late);
        window::refresh();
    } else {
        schedule();
    }
}

/// An envelope revealed after a parse had drawn it as ciphertext.
struct Late {
    owner: u64,
    /// Its start and length, to tell its rows from others without hashing.
    prefix: [u8; PREFIX],
    length: usize,
    text: zeroize::Zeroizing<String>,
    /// By message ID, each row showing it.
    rows: HashMap<u64, LateRow>,
}

#[derive(Default)]
struct LateRow {
    /// The row was made to draw again.
    forced: bool,
    /// The message and prepared message rebuilt with the plaintext, once
    /// tried: `Some(None)` if that failed. Kept for the life of Phoenix.
    built: Option<Option<projection::RebuiltRow>>,
}

impl LateRow {
    /// The message rebuilt for this row from the message at `msg`, the one
    /// it is given now: `Some(None)` if rebuilding failed, `None` if it is
    /// to be rebuilt. A new message from Phoenix (a reaction) is rebuilt
    /// with the plaintext kept.
    fn built_from(&self, msg: *const u8) -> Option<Option<&projection::RebuiltRow>> {
        match &self.built {
            Some(Some(row)) if !row.matches(msg) => None,
            built => built.as_ref().map(Option::as_ref),
        }
    }
}

/// Most envelopes revealed late that are kept.
const MOST_LATE: usize = 256;

static LATE: LazyLock<Mutex<HashMap<[u8; 32], Late>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Whether any envelope was revealed late: rows check nothing more until one is.
static ANY_LATE: AtomicBool = AtomicBool::new(false);

/// Keeps `envelope` as revealed late if a parse already drew it as
/// ciphertext (`closed`). An empty placeholder gives way to text, and its
/// rows are drawn again.
fn mark_late(
    late: &mut HashMap<[u8; 32], Late>,
    closed: bool,
    owner: u64,
    envelope: &str,
    plaintext: &str,
) -> bool {
    let Some(prefix) = envelope.as_bytes().get(..PREFIX).and_then(|start| <[u8; PREFIX]>::try_from(start).ok()) else {
        return false;
    };
    let digest = key(envelope.as_bytes());
    if let Some(entry) = late.get_mut(&digest) {
        if entry.text.is_empty() && !plaintext.is_empty() {
            entry.text = zeroize::Zeroizing::new(plaintext.to_owned());
            entry.rows.clear();
        }
        return true;
    }
    if !closed {
        return false;
    }
    if late.len() >= MOST_LATE {
        late.clear();
    }
    late.insert(
        digest,
        Late {
            owner,
            prefix,
            length: envelope.len(),
            text: zeroize::Zeroizing::new(plaintext.to_owned()),
            rows: HashMap::new(),
        },
    );
    true
}

/// The digest of the envelope revealed late that `content` is, if it is one.
fn late_digest(late: &HashMap<[u8; 32], Late>, content: &[u8]) -> Option<[u8; 32]> {
    let prefix = content.get(..PREFIX)?;
    if !late.values().any(|entry| entry.length == content.len() && entry.prefix == prefix) {
        return None;
    }
    let digest = key(content);
    late.contains_key(&digest).then_some(digest)
}

/// Whether the row of `this` shows an envelope revealed late and must be
/// drawn again, once, to show it rebuilt.
pub(crate) fn should_force_row(this: *const c_void) -> bool {
    if !ANY_LATE.load(Ordering::Acquire) {
        return false;
    }
    std::panic::catch_unwind(|| {
        let Some(msg) = projection::row_message(this) else {
            return false;
        };
        // SAFETY: `row_message` checked the whole message is readable.
        let Some((_, id, _, content)) = (unsafe { projection::message_text(msg) }) else {
            return false;
        };
        let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(digest) = late_digest(&late, content) else {
            return false;
        };
        late.get_mut(&digest)
            .is_some_and(|entry| !std::mem::replace(&mut entry.rows.entry(id).or_default().forced, true))
    })
    .unwrap_or(false)
}

/// Gives the row of `this`, if it shows an envelope revealed late, a
/// message rebuilt with the plaintext for the length of this draw.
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
    if !ANY_LATE.load(Ordering::Acquire) || (prepared as usize) < 0x10000 {
        return None;
    }
    let msg = projection::row_message(this)?;
    // SAFETY: `row_message` checked the whole message is readable.
    let (channel, id, author, content) = unsafe { projection::message_text(msg)? };
    let (digest, text) = {
        let mut late = LATE.lock().unwrap_or_else(PoisonError::into_inner);
        let digest = late_digest(&late, content)?;
        let entry = late.get_mut(&digest)?;
        match entry.rows.entry(id).or_default().built_from(msg) {
            Some(Some(row)) => return unsafe { row.swap(this, prepared) },
            Some(None) => return None,
            None => {}
        }
        (digest, entry.text.clone())
    };
    let built = unsafe {
        projection::rebuild_with_text(ops, msg, row_ctx, app_cx, channel, id, author, &text, projection::Leave::default())
    };
    let guard = built.as_ref().and_then(|row| unsafe { row.swap(this, prepared) });
    if let Some(entry) = LATE.lock().unwrap_or_else(PoisonError::into_inner).get_mut(&digest) {
        entry.rows.entry(id).or_default().built = Some(built);
    }
    guard
}

/// Replaces any cached placeholder (such as `"📎 Decrypting…"`) for `envelope`
/// with its final projected text (including `""` for captionless attachments).
pub(crate) fn set_projected(owner: u64, envelope: &str, text: &str) {
    if !send::looks_encrypted(envelope) {
        return;
    }
    let digest = key(envelope.as_bytes());
    let mut cache = FAST_CACHE.write().unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= MAX_ENTRIES && !cache.contains_key(&digest) {
        cache.clear();
    }
    cache.insert(digest, CachedText::new(owner, text.to_owned()));
}

/// Asks for scans soon and a little later, for copies Phoenix makes after
/// the first one (layout, replies, notifications).
pub(crate) fn schedule() {
    if HOOKS_INSTALLED.load(Ordering::Acquire) {
        return;
    }
    let now = Instant::now();
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if state.replacements.is_empty() {
        return;
    }
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("protoncord-reveal".into())
            .stack_size(256 * 1024)
            .spawn(scanner);
    });
    state.due.extend([
        now + Duration::from_millis(300),
        now + Duration::from_secs(2),
        now + Duration::from_secs(6),
    ]);
    drop(state);
    WAKE.notify_one();
}

fn scanner() {
    loop {
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = Instant::now();
            let next = state.due.iter().min().copied();
            match next {
                Some(at) if at <= now => {
                    state.due.retain(|&due| due > now);
                    break;
                }
                Some(at) => {
                    state = WAKE
                        .wait_timeout(state, at - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => state = WAKE.wait(state).unwrap_or_else(PoisonError::into_inner),
            }
        }
        drop(state);
        let started = Instant::now();
        let patched = std::panic::catch_unwind(scan).unwrap_or(0);
        if patched > 0 {
            log(
                "reveal",
                "INFO",
                &format!(
                    "showed {patched} decrypted message copies ({} ms)",
                    started.elapsed().as_millis()
                ),
            );
            window::refresh();
        }
    }
}

fn read(address: usize, buffer: &mut [u8]) -> bool {
    let mut copied = 0;
    // SAFETY: ReadProcessMemory validates the range and fails rather than
    // faulting if another thread frees it.
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut copied,
        ) != 0
            && copied == buffer.len()
    }
}

fn write(address: usize, bytes: &[u8]) -> bool {
    let mut copied = 0;
    // SAFETY: as for `read`; only bytes just matched as a registered
    // envelope's text are written, with text of the same length.
    unsafe {
        WriteProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            bytes.as_ptr().cast(),
            bytes.len(),
            &mut copied,
        ) != 0
            && copied == bytes.len()
    }
}

/// One pass over Phoenix's private read-write memory. Returns how many
/// copies were replaced.
fn scan() -> usize {
    let (replacements, candidates) = {
        let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut candidates = BTreeMap::<_, BTreeSet<_>>::new();
        for (_, prefix, length) in &state.order {
            candidates.entry(*prefix).or_default().insert(*length);
        }
        let owners: BTreeMap<_, _> = state
            .replacements
            .iter()
            .map(|(digest, entry)| (*digest, entry.owner))
            .collect();
        (owners, candidates)
    };
    if replacements.is_empty() {
        return 0;
    }
    let (prefixes, lengths): (Vec<_>, Vec<_>) = candidates.into_iter().unzip();
    let Ok(finder) = AhoCorasick::new(&prefixes) else {
        return 0;
    };
    let mut patched = 0;
    let mut address = 0x10000usize;
    let mut buffer = vec![0u8; CHUNK + MAX_TEXT + 8];
    while address < 0x7fff_ffff_0000 {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries only; `info` is a valid output.
        if unsafe {
            VirtualQuery(
                address as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        } == 0
        {
            break;
        }
        let (base, size) = (info.BaseAddress as usize, info.RegionSize);
        let next = base + size;
        let readable = info.State == MEM_COMMIT
            && info.Type == MEM_PRIVATE
            && info.Protect & PAGE_READWRITE != 0
            && info.Protect & PAGE_GUARD == 0;
        if readable {
            let mut offset = 0;
            while offset < size {
                let length = (size - offset).min(CHUNK + MAX_TEXT);
                let chunk = &mut buffer[..length];
                if read(base + offset, chunk) {
                    for found in finder.find_iter(&*chunk) {
                        let at = found.start();
                        if at >= CHUNK && offset + CHUNK < size {
                            break; // the next chunk covers it
                        }
                        for length in &lengths[found.pattern().as_usize()] {
                            if replace_at(chunk, base + offset, at, *length, &replacements) {
                                patched += 1;
                                break;
                            }
                        }
                    }
                }
                offset += CHUNK;
            }
        }
        if next <= address {
            break;
        }
        address = next;
    }
    patched
}

fn replace_at(
    chunk: &[u8],
    origin: usize,
    at: usize,
    length: usize,
    replacements: &BTreeMap<[u8; 32], u64>,
) -> bool {
    let end = at + length;
    let Some(bytes) = chunk.get(at..end) else {
        return false;
    };
    let digest = key(bytes);
    let Some(owner) = replacements.get(&digest) else {
        return false;
    };
    // No scanner snapshot retains plaintext across unload. Serialize the final
    // write with revocation and reject work queued by a previous generation.
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(entry) = state
        .replacements
        .get(&digest)
        .filter(|e| e.owner == *owner)
    else {
        return false;
    };
    let display = replacement(length, &entry.text);
    // Recheck the live bytes immediately before writing. The scanned chunk
    // is a snapshot and Phoenix may already have freed or reused the bytes.
    let mut live = [0; MAX_TEXT];
    if !read(origin + at, &mut live[..length]) || live[..length] != *bytes {
        return false;
    }
    write(origin + at, &display)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both parsers are found on every Windows build kept for the tests and
    /// the installed one, and neither takes more arguments than its detour
    /// passes on: a hook refused at startup costs Secure Messaging its
    /// direct decryption. 2.0.101989's `rules` parser takes one more than
    /// 2.0.101652's, and both must still be hooked.
    #[test]
    fn both_parsers_plan_and_their_detours_pass_on_every_argument() {
        let mut builds: Vec<_> =
            protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").collect();
        for (version, path) in protoncord_hook::builds::windows_history() {
            if !builds.iter().any(|(_, other)| *other == path) {
                builds.push((format!("win-x64/{version}"), path));
            }
        }
        builds.extend(protoncord_hook::builds::installed().map(|path| ("installed".to_owned(), path)));
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
            let anchors = Anchors::new(&image, ui);
            let (parse_md, old_md) = find_markdown(&anchors);
            let plan = plan(&image, &parse_md, &old_md).unwrap_or_else(|error| panic!("{target}: {error}"));
            for (name, function, passes) in
                [("discord-markdown", plan.parse_md, PARSE_MD_ARGUMENTS), ("rules", plan.old_md, OLD_MD_ARGUMENTS)]
            {
                let takes = protoncord_hook::arguments::arguments(&image, function);
                eprintln!("{target}: {name} parser at {:x} takes {takes:?}", function - image.base());
                assert!(takes.is_none_or(|takes| takes <= passes), "{target}: the {name} parser takes {takes:?}");
            }
        }
    }

    #[test]
    fn reload_revokes_cached_plaintext_and_rejects_late_registration() {
        use std::sync::atomic::AtomicUsize;
        static OLD_CALLS: AtomicUsize = AtomicUsize::new(0);
        let old = u64::MAX - 1;
        let new = u64::MAX;
        const CIPHERTEXT: &str = "synthetic test record";
        let ciphertext = CIPHERTEXT.as_bytes();
        set_decryptor(
            old,
            || true,
            Box::new(|_, text| {
                if text != CIPHERTEXT {
                    return None;
                }
                OLD_CALLS.fetch_add(1, Ordering::Relaxed);
                Some("old".into())
            }),
        )
        .unwrap();
        assert_eq!(resolve_for_render(ciphertext).as_deref(), Some("old"));
        assert_eq!(resolve_for_render(ciphertext).as_deref(), Some("old"));
        revoke_generation(old);
        assert_eq!(resolve_for_render(ciphertext), None);
        assert!(set_decryptor(old, || false, Box::new(|_, _| unreachable!())).is_err());
        set_decryptor(
            new,
            || true,
            Box::new(|_, text| (text == CIPHERTEXT).then(|| "new".into())),
        )
        .unwrap();
        revoke_generation(old);
        assert_eq!(resolve_for_render(ciphertext).as_deref(), Some("new"));
        assert_eq!(OLD_CALLS.load(Ordering::Relaxed), 1);
        revoke_generation(new);
        assert_eq!(resolve_for_render(ciphertext), None);
    }

    #[test]
    fn reload_revokes_queued_replacements_before_the_next_generation() {
        let old = u64::MAX - 2;
        let new = u64::MAX - 3;
        let envelope = protonncord_pcem::announce(
            &protonncord_pcem::Identity::generate(protonncord_pcem::now()).unwrap(),
            "100000000000000001",
        )
        .unwrap();
        let mut displayed = envelope.as_bytes().to_vec();
        let address = displayed.as_mut_ptr() as usize;
        let digest = key(envelope.as_bytes());
        let queued = BTreeMap::from([(digest, old)]);
        assert!(cache_reveal(old, || true, &envelope, "old"));
        assert!(!cache_reveal(old, || true, &envelope, "old"));
        revoke_generation(old);
        assert!(!cache_reveal(old, || false, &envelope, "late"));
        assert!(cache_reveal(new, || true, &envelope, "new"));
        assert!(!replace_at(
            envelope.as_bytes(),
            address,
            0,
            envelope.len(),
            &queued
        ));
        assert_eq!(displayed, envelope.as_bytes());
        assert_eq!(
            resolve_for_render(envelope.as_bytes()).as_deref(),
            Some("new")
        );
        revoke_generation(new);
    }

    #[test]
    fn shown_as_requires_every_parse_to_draw_the_same_plaintext() {
        let shown = "PCEM3:synthetic shown envelope";
        let blank = "PCEM3:synthetic ciphertext envelope";
        let mixed = "PCEM3:synthetic edited envelope";
        note_rendered(key(shown.as_bytes()), Some("hello"));
        note_rendered(key(shown.as_bytes()), Some("hello"));
        assert!(shown_as(shown, "hello"));
        assert!(!shown_as(shown, "hello world"));
        // Once a parse drew ciphertext, the row may still show it.
        note_rendered(key(blank.as_bytes()), None);
        note_rendered(key(blank.as_bytes()), Some("hello"));
        assert!(!shown_as(blank, "hello"));
        note_rendered(key(mixed.as_bytes()), Some("one"));
        note_rendered(key(mixed.as_bytes()), Some("two"));
        assert!(!shown_as(mixed, "two"));
        assert!(!shown_as("PCEM3:never drawn", "hello"));
    }

    #[test]
    fn only_an_envelope_already_drawn_closed_is_revealed_late() {
        let envelope = format!("PCEM3:{}", "A".repeat(40));
        let other = format!("PCEM3:{}B", "A".repeat(39));
        let mut late = HashMap::new();
        assert!(!mark_late(&mut late, false, 1, &envelope, "hi"), "a row not drawn yet parses the plaintext");
        assert!(late.is_empty());
        assert!(mark_late(&mut late, true, 1, &envelope, "hi"));
        assert!(!mark_late(&mut late, true, 1, "PCEM3:short", "hi"));
        // Its rows are found by the whole envelope, not its start.
        assert_eq!(late_digest(&late, envelope.as_bytes()), Some(key(envelope.as_bytes())));
        assert_eq!(late_digest(&late, other.as_bytes()), None);
        assert_eq!(late_digest(&late, &envelope.as_bytes()[..30]), None);
        // The first text stays; an empty placeholder gives way and its rows
        // are drawn again.
        let digest = key(envelope.as_bytes());
        late.get_mut(&digest).unwrap().rows.insert(7, LateRow { forced: true, built: Some(None) });
        assert!(mark_late(&mut late, true, 1, &envelope, "later"));
        assert_eq!(late[&digest].text.as_str(), "hi");
        assert_eq!(late[&digest].rows.len(), 1);
        late.get_mut(&digest).unwrap().text = zeroize::Zeroizing::new(String::new());
        assert!(mark_late(&mut late, false, 1, &envelope, "now"));
        assert_eq!(late[&digest].text.as_str(), "now");
        assert!(late[&digest].rows.is_empty());
    }

    #[test]
    fn replacements_keep_the_envelope_length() {
        assert_eq!(replacement(10, "hi"), "hi\u{2060}\u{2060}  ".as_bytes());
        let long = replacement(8, "abcdefghijkl");
        assert_eq!(long.len(), 8);
        assert!(std::str::from_utf8(&long).unwrap().starts_with("abcde"));
        assert_eq!(
            replacement(9, "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}").len(),
            9
        );
    }

    #[test]
    fn scans_replace_canonical_envelopes_and_preserve_escaped_json() {
        // Keep unrelated tests' allocations and generation teardown out of
        // this process-wide test. Derive the exact name from the test thread.
        const CHILD: &str = "PROTONCORD_ISOLATED_REVEAL_TEST";
        if std::env::var_os(CHILD).is_none() {
            let test = std::thread::current();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test.name().expect("named test thread")])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let report = String::from_utf8_lossy(&result.stdout);
            assert!(result.status.success() && report.contains("1 passed"), "{report}\n{}", String::from_utf8_lossy(&result.stderr));
            return;
        }
        let user = "100000000000000001";
        let envelope = protonncord_pcem::announce(
            &protonncord_pcem::Identity::generate(protonncord_pcem::now()).unwrap(),
            user,
        )
        .unwrap();
        let mut whole = envelope.clone().into_bytes();
        whole.extend_from_slice(b"\0tail");
        let json = serde_json::json!({"content": &envelope}).to_string();
        let expected = json.clone();
        // add() also schedules a worker, which could consume the match
        // before the synchronous assertion ran on a busy build machine.
        assert!(cache_reveal(43, || true, &envelope, "hey"));
        assert!(scan() >= 1);
        assert!(
            whole.starts_with("hey\u{2060}".as_bytes()),
            "{:?}",
            String::from_utf8_lossy(&whole)
        );
        assert!(whole.ends_with(b"\0tail"));
        assert_eq!(json, expected);
    }

    #[test]
    fn a_late_row_is_rebuilt_when_phoenix_gives_it_a_new_message() {
        let original = projection::TestMessage::new();
        let reacted = projection::TestMessage::new();
        let mut row = LateRow::default();
        assert!(row.built_from(original.ptr()).is_none());
        row.built = Some(Some(original.rebuilt()));
        assert!(matches!(row.built_from(original.ptr()), Some(Some(_))));
        // A reaction: the copy has the old message's reactions.
        assert!(row.built_from(reacted.ptr()).is_none());
        row.built = Some(Some(reacted.rebuilt()));
        assert_eq!(original.weak(), 1);
        assert!(matches!(row.built_from(reacted.ptr()), Some(Some(_))));
        // A failed rebuild is not tried again on every draw.
        row.built = Some(None);
        assert!(matches!(row.built_from(reacted.ptr()), Some(None)));
    }
}
