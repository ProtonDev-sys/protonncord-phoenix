//! Keeps plaintext out of protected conversations.
//!
//! Independent gates sit on Phoenix's send path:
//!
//! - The **body gate**, in the construction of a new message's request body,
//!   sees a message with attachments before it is serialized. Its drafts'
//!   upload reservations say which conversation it is for; in a protected
//!   one the encrypting plugin seals its text and files together, or the
//!   text is emptied, so the message is refused.
//! - The **edit gate**, in the serializer of every request's JSON body, sees
//!   an edit of a message before its body is written. In a protected
//!   conversation it asks the encrypting plugin for a new envelope for that
//!   message, or empties the text, so the edit is refused.
//! - The **serialized-body gate**, in the same serializer once the body is
//!   written, sees the route and the body's bytes where Phoenix always puts
//!   them. The text of a new message into a protected conversation becomes
//!   the encrypting plugin's ciphertext here: the route names the
//!   conversation, which the message itself does not. A request that would
//!   carry anything else but ciphertext there has its body blanked, so
//!   Discord refuses it and Phoenix shows it as failed; one whose body
//!   cannot be found is sent nowhere. A draft's upload reservation gets a
//!   random name here, and a forward becomes an encrypted copy.
//! - The **transport gate**, in the request builder every Discord API call
//!   passes through, checks a request the serialized-body gate did not see
//!   (its hook could not be installed): it searches the built request for
//!   the body, so it is the second line and not the first. A request that
//!   gate settled is left alone, since the search would find nothing of it.
//! - The **response gate**, in the REST executor that runs the serializer
//!   and the builder, tells them which request is being built: the route is
//!   kept in the executor's future. It also sees Discord's answers, and
//!   points the uploads of drafts in protected conversations at the loopback
//!   server (see `crate::drafts`).
//!
//! The body gate and the transport gate also give plugins' upload hooks
//! (`crate::uploads`) the files sent elsewhere.
//!
//! None depends on a plugin: with Secure Messaging unloaded, reloading or
//! faulted, protected conversations cannot send. Layouts are documented in
//! docs/phoenix-internals.md.

use crate::{code, drafts::Transfer, log, policy, presealed::Attached, settings, sites::Site};
use iced_x86::{Code, Register};
use protoncord_hook::{Image, memory};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::{BTreeSet, HashSet, VecDeque},
    sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, atomic::{AtomicUsize, Ordering}},
    time::{Duration, Instant},
};

/// The first of `CreateMessage`'s field names as its serializer writes
/// them, `content` and `nonce` coming next. 2208 inlines the serializer
/// into the body construction; 2498 keeps it apart, called only by the
/// body construction. Each name is passed with its length, and the build
/// may keep it inside a longer string (2.0.101321 has `content` only as the
/// start of `contentrank`).
pub(crate) const BODY_ANCHOR: &[u8] = b"mobile_network_type";
/// The field whose offset the serializer passes along with this name.
const CONTENT_FIELD: &[u8] = b"content";
const NONCE_FIELD: &[u8] = b"nonce";
/// Loaded together only by the REST request builder: header names it adds.
pub(crate) const REST_ANCHOR: &[u8] = b"X-Installation-ID";
pub(crate) const REST_SECOND_ANCHOR: &[u8] = b"X-Fingerprint";
/// Loaded only by the request body serializer: its error for a request
/// whose own content type is not a header value.
pub(crate) const SERIALIZER_ANCHOR: &[u8] = b"invalid Content-Type";

/// `CreateMessage.content`, as the serializer reads it (`+0xE0` in 2208 and
/// 2498); set when the gates are installed.
static CONTENT: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn content() -> usize {
    CONTENT.load(Ordering::Acquire)
}
/// `CreateMessage.attachments`: a `Vec` of uploaded attachments. The message
/// does not say which conversation it is for: 2208 kept the channel and the
/// account past its serialized fields (`+0x228`, `+0x230`), 2498 keeps
/// neither there.
const ATTACHMENTS: usize = 0x110;
/// An uploaded attachment's size and fields.
const ATTACHMENT: usize = 0xF0;
const FILENAME: usize = 0x28;
const UPLOADED_FILENAME: usize = 0x40;
const DESCRIPTION: usize = 0xA0;
const CONTENT_TYPE: usize = 0xD0;
const SPOILER: usize = 0xE8;
/// The capacity Phoenix stores for an absent optional string.
const ABSENT: usize = usize::MAX;
/// `Option<bool>::None`.
const NO_FLAG: u8 = 2;
/// Where a request's route was once looked for: just past the request
/// description, in whatever its caller keeps there. A send keeps the route
/// `String` there; an edit keeps a pointer, then the route's pointer and
/// length. Only a fallback now: see `request_paths`.
const ROUTE: usize = 0x218;
/// Where the REST executor's future keeps the route's pointer and length:
/// its working copy, then the argument it was created with.
const FUTURE_ROUTES: [usize; 2] = [0x1E8, 0x78];
/// How much of the executor's future is searched for a route when neither
/// place holds one.
const FUTURE_WINDOW: usize = 0x400;
/// A `serde_json::Value` holding a string: its first word, then the
/// `String`. An object's first words are its entries' `Vec`.
const VALUE_STRING: usize = 0x8000_0000_0000_0003;
/// The first word of a JSON null.
const VALUE_NULL: usize = 0x8000_0000_0000_0000;
/// An entry of a JSON object: the key `String`, then the value.
const ENTRY: usize = 0x68;
const ENTRY_VALUE: usize = 0x18;
/// More fields than any message body has.
const MAX_FIELDS: usize = 64;
/// How many pointers deep from the builder's output the body is looked for.
/// It was found three deep, through the executor's frame, so offsets alone
/// are not relied on: the body is recognised by its content.
const BODY_DEPTH: u32 = 3;
const BODY_WINDOW: usize = 0x100;
/// How many blocks a search for a body reads.
const BODY_BLOCKS: usize = 4096;

/// Largest attachment the messaging download API will return.
pub(crate) const MAX_ATTACHMENT_BYTES: usize = crate::net::MAX_DOWNLOAD;

type Function = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
/// The REST request builder. Its fifth argument, since Phoenix 2.0.100863,
/// is whether the request leaves out the client's own headers, the
/// account's authorization among them.
type Builder = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize;

/// Development observers (see `crate::probe`): called with a message before
/// the body gate, with a request description before it is built, and with
/// the built request after the transport gate. Unset in normal runs.
pub(crate) struct Observers {
    pub(crate) body: fn(usize),
    pub(crate) before_request: fn(usize),
    pub(crate) after_request: fn(usize, usize),
    /// With the serializer's output, the value it wrote and the request,
    /// once a body is written.
    pub(crate) serialized: fn(usize, usize, usize),
}

pub(crate) static OBSERVERS: OnceLock<Observers> = OnceLock::new();

static BODY: OnceLock<Function> = OnceLock::new();
static REST: OnceLock<Builder> = OnceLock::new();
static EXECUTOR: OnceLock<Function> = OnceLock::new();
static SERIALIZER: OnceLock<Function> = OnceLock::new();

thread_local! {
    /// The REST executor future being polled on this thread. It runs the
    /// serializer and the builder itself, and holds their request's route.
    static POLLING: Cell<usize> = const { Cell::new(0) };
}

/// The request body serializer. The executor passes it the body and the
/// request, as the edit gate expects, only if nothing else calls it.
pub(crate) fn find_serializer(anchors: &settings::Anchors, executor: &Site) -> Site {
    let site = unique(
        anchors.functions_loading(SERIALIZER_ANCHOR),
        "request body serializer",
    )?;
    if callers(anchors.image, site) != [executor.clone()?] {
        return Err("the request body serializer is not called by the REST executor alone".into());
    }
    Ok(site)
}

/// The REST executor: the builder's only caller.
pub(crate) fn find_executor(image: &Image, rest: &Site) -> Site {
    match callers(image, rest.clone()?)[..] {
        [one] => Ok(one),
        ref several => Err(format!("the REST executor: {} candidates", several.len())),
    }
}

/// The body construction, `fn(out, &CreateMessage)`: the serializer if it
/// takes the message second, or else the serializer's only caller.
pub(crate) fn find_body(anchors: &settings::Anchors) -> Site {
    // Analytics events have a `mobile_network_type` field too, but no
    // `content` and `nonce` after it.
    let serializer = unique(
        anchors
            .functions_loading(BODY_ANCHOR)
            .into_iter()
            .filter(|&function| message_fields(anchors.image, function).is_some())
            .collect(),
        "message body construction",
    )?;
    let site = match message_fields(anchors.image, serializer) {
        Some((Register::RDX, _)) => serializer,
        Some((Register::RCX, _)) => match callers(anchors.image, serializer)[..] {
            [one] => one,
            ref several => return Err(format!("the message serializer has {} callers", several.len())),
        },
        _ => return Err("the message serializer does not read a message argument".into()),
    };
    body_content(anchors.image, site).map(|_| site)
}

/// Which argument register the function at `function` reads
/// `CreateMessage` from as it serializes it, and the content's offset in
/// it: the field names are loaded each just after `lea r9, [message +
/// field]`.
fn message_fields(image: &Image, function: usize) -> Option<(Register, usize)> {
    let body = code::function(image, function)?;
    // A field's name: its text, then its length.
    let loads = |text: &[u8]| {
        body.iter().enumerate().position(|(at, instruction)| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && image.read(instruction.ip_rel_memory_address() as usize, text.len()) == Some(text)
                && body[at + 1..].iter().take(3).any(|length| {
                    length.code() == Code::Mov_r32_imm32
                        && length.op0_register() == Register::R8D
                        && length.immediate32() as usize == text.len()
                })
        })
    };
    // The field's address, set up just before its name.
    let field = |name: usize| {
        body[name.saturating_sub(3)..name]
            .iter()
            .rposition(|instruction| {
                instruction.code() == Code::Lea_r64_m && instruction.op0_register() == Register::R9
            })
            .map(|at| name.saturating_sub(3) + at)
    };
    let first = field(loads(BODY_ANCHOR)?)?;
    let content = field(loads(CONTENT_FIELD)?)?;
    let nonce = field(loads(NONCE_FIELD)?)?;
    (first < content && content < nonce).then_some(())?;
    let base = body[first].memory_base();
    let argument = code::argument_in(&body, first, base)?;
    let offset = code::displacement(&body[content], base)?;
    (body[content].memory_base() == base).then_some((argument, offset))
}

/// Checks that the function at `site` builds a message body, `fn(out,
/// &CreateMessage)`, and returns where the message's content is. Either it
/// serializes the message itself, or it calls the one function that does
/// with the message it was given.
fn body_content(image: &Image, site: usize) -> Result<usize, String> {
    if image.function(site).map(|(start, _)| start) != Some(site) {
        return Err("the message body construction changed".into());
    }
    if let Some((Register::RDX, content)) = message_fields(image, site) {
        return Ok(content);
    }
    let body = code::function(image, site).ok_or("the message body construction is unreadable")?;
    let mut found: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, instruction)| {
            instruction.mnemonic() == iced_x86::Mnemonic::Call && instruction.op0_kind() == iced_x86::OpKind::NearBranch64
        })
        .filter(|&(index, _)| code::argument_in(&body, index, Register::RCX) == Some(Register::RDX))
        .filter_map(|(_, call)| match message_fields(image, call.near_branch64() as usize) {
            Some((Register::RCX, content)) => Some(content),
            _ => None,
        })
        .collect();
    found.dedup();
    match found[..] {
        [content] => Ok(content),
        _ => Err("the message body construction changed".into()),
    }
}

/// The function loading both header names.
pub(crate) fn find_rest(anchors: &settings::Anchors) -> Site {
    let second = anchors.functions_loading(REST_SECOND_ANCHOR);
    unique(
        anchors
            .functions_loading(REST_ANCHOR)
            .into_iter()
            .filter(|function| second.contains(function))
            .collect(),
        "REST request builder",
    )
}

fn unique(mut found: Vec<usize>, what: &str) -> Site {
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        [] => Err(format!("this Phoenix build has no known {what}")),
        _ => Err(format!("{what}: {} candidates", found.len())),
    }
}

pub(crate) struct Plan {
    body: usize,
    /// `CreateMessage.content`, read from the body construction's code.
    content: usize,
    rest: usize,
    /// The REST executor: the builder's only caller.
    executor: usize,
    /// The request body serializer, for the edit gate. Without it edits in
    /// protected conversations are refused.
    serializer: Result<usize, String>,
}

impl Plan {
    pub(crate) fn serializer(&self) -> &Result<usize, String> {
        &self.serializer
    }
}

fn check(image: &Image, site: usize, anchor: &[u8], what: &str) -> Result<usize, String> {
    let entry = image.function(site).map(|(start, _)| start);
    if entry != Some(site) || code::loads_text(image, site, anchor).is_none() {
        return Err(format!("the {what} changed"));
    }
    Ok(site)
}

/// The functions that call `target`.
fn callers(image: &Image, target: usize) -> Vec<usize> {
    let mut callers: Vec<usize> = image
        .call_references(&[target])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    callers
}

/// Whether the function starting at `function` has a `call rel32` of
/// `target`.
fn calls(image: &Image, function: usize, target: usize) -> bool {
    image.function_code(function).is_some_and(|code| {
        code.windows(5).enumerate().any(|(at, call)| {
            let delta = i32::from_le_bytes(call[1..].try_into().unwrap()) as isize;
            call[0] == 0xe8 && (function + at + 5).checked_add_signed(delta) == Some(target)
        })
    })
}

/// Checks the sites without searching the image. The search found the
/// executor and the serializer by who calls what in the whole build; here
/// each must still make that call, which a site from another build would not.
pub(crate) fn plan(
    image: &Image,
    body: &Site,
    rest: &Site,
    executor: &Site,
    serializer: &Site,
) -> Result<Plan, String> {
    let rest = check(image, rest.clone()?, REST_ANCHOR, "REST request builder")?;
    check(image, rest, REST_SECOND_ANCHOR, "REST request builder")?;
    let executor = executor.clone()?;
    if !calls(image, executor, rest) {
        return Err("the REST executor changed".into());
    }
    let body = body.clone()?;
    let content = body_content(image, body)?;
    Ok(Plan {
        body,
        content,
        rest,
        executor,
        serializer: serializer.clone().and_then(|site| {
            let site = check(image, site, SERIALIZER_ANCHOR, "request body serializer")?;
            if !calls(image, executor, site) {
                return Err("the REST executor no longer calls the request body serializer".into());
            }
            Ok(site)
        }),
    })
}

/// Hooks the gates.
///
/// # Safety
/// No thread may run any of their functions: call it before Phoenix's entry
/// point.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: forwarded from the caller; each detour takes what its target
    // takes, which `protoncord_hook::hook` checks.
    CONTENT.store(plan.content, Ordering::Release);
    unsafe {
        let body = protoncord_hook::hook(image, plan.body, protoncord_hook::detour!(body_gate, 4))?;
        let rest = protoncord_hook::hook(image, plan.rest, protoncord_hook::detour!(transport_gate, 5))?;
        let _ = BODY.set(std::mem::transmute::<usize, Function>(body));
        let _ = REST.set(std::mem::transmute::<usize, Builder>(rest));
        // Without it, drafts in protected conversations are refused.
        match protoncord_hook::hook(image, plan.executor, protoncord_hook::detour!(response_gate, 4)) {
            Ok(executor) => {
                let _ = EXECUTOR.set(std::mem::transmute::<usize, Function>(executor));
            }
            Err(error) => degrade(format!("cannot see Discord's answers: {error}")),
        }
        // Without it, the transport gate refuses edits in protected
        // conversations.
        match plan
            .serializer
            .and_then(|site| protoncord_hook::hook(image, site, protoncord_hook::detour!(serializer_gate, 4)))
        {
            Ok(serializer) => {
                let _ = SERIALIZER.set(std::mem::transmute::<usize, Function>(serializer));
            }
            Err(error) => degrade(format!("encrypted messages cannot be edited: {error}")),
        }
    }
    Ok(())
}

/// What the gates could not do although they are installed. They are
/// installed before the log is open, so it is kept for `crate::startup`.
static DEGRADED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn degrade(what: String) {
    DEGRADED.lock().unwrap_or_else(PoisonError::into_inner).push(what);
}

pub(crate) fn degraded() -> Vec<String> {
    DEGRADED.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

// ---------------------------------------------------------------------------
// What counts as ciphertext.

/// Whether this is a complete, canonical PCEM envelope or announcement.
pub(crate) fn looks_encrypted(text: &str) -> bool {
    protonncord_pcem::is_wire(text)
}

struct Authorized {
    channel: u64,
    /// The message an edit's envelope was sealed for; none for a new one.
    message: Option<u64>,
    digest: [u8; 32],
    /// The encrypted files' names and uploaded names, for a message with
    /// attachments.
    files: Vec<(String, String)>,
    /// For an edit, whether the message's files become `files`: it keeps
    /// the ones it has otherwise.
    refiles: bool,
    /// Those files' upload: the message leaves once it is done.
    transfer: Option<Arc<Transfer>>,
    made: Instant,
}

/// How long what a gate sealed may still leave: a message with attachments
/// can wait for slow uploads ahead of it. Its own upload does not count.
const AUTHORIZED_FOR: Duration = Duration::from_secs(120);

impl Authorized {
    fn valid(&self, now: Instant) -> bool {
        let since = match self.transfer.as_ref().map(|transfer| transfer.ended()) {
            Some(None) => return true,
            Some(Some((_, ended))) => ended.max(self.made),
            None => self.made,
        };
        now.saturating_duration_since(since) < AUTHORIZED_FOR
    }
}

static AUTHORIZED: Mutex<VecDeque<Authorized>> = Mutex::new(VecDeque::new());

fn authorize(
    channel: u64,
    message: Option<u64>,
    text: &str,
    files: Vec<(String, String)>,
    transfer: Option<Arc<Transfer>>,
) {
    let digest = Sha256::digest(text).into();
    note_authorized(Authorized { channel, message, digest, files, refiles: false, transfer, made: Instant::now() });
}

fn note_authorized(record: Authorized) {
    let mut pending = AUTHORIZED.lock().unwrap_or_else(PoisonError::into_inner);
    if pending.len() >= 256 {
        pending.pop_front();
    }
    pending.push_back(record);
}

/// The upload the message with the envelope `text` has to wait for, if it
/// is not done.
pub(crate) fn uploading(text: &str) -> Option<Arc<Transfer>> {
    let digest: [u8; 32] = Sha256::digest(text).into();
    let pending = AUTHORIZED.lock().unwrap_or_else(PoisonError::into_inner);
    let record = pending.iter().find(|record| record.message.is_none() && record.digest == digest)?;
    record.transfer.clone().filter(|transfer| transfer.ended().is_none())
}

/// Where in `pending` exactly this was authorized, among those still valid.
fn authorized_at(
    pending: &mut VecDeque<Authorized>,
    channel: u64,
    message: Option<u64>,
    text: &str,
    files: &[(String, String)],
) -> Option<usize> {
    let now = Instant::now();
    pending.retain(|record| record.valid(now));
    let digest: [u8; 32] = Sha256::digest(text).into();
    pending.iter().position(|record| {
        record.channel == channel && record.message == message && record.digest == digest && record.files == files
    })
}

/// Uses up what authorized exactly this, and gives its upload. None if
/// nothing did.
fn consume(channel: u64, message: Option<u64>, text: &str, files: &[(String, String)]) -> Option<Option<Arc<Transfer>>> {
    let mut pending = AUTHORIZED.lock().unwrap_or_else(PoisonError::into_inner);
    let index = authorized_at(&mut pending, channel, message, text, files)?;
    pending.remove(index).map(|record| record.transfer)
}

/// Whether a gate sealed exactly this text for a new message that has not
/// left yet.
fn awaits_sending(channel: u64, text: &str) -> bool {
    let mut pending = AUTHORIZED.lock().unwrap_or_else(PoisonError::into_inner);
    authorized_at(&mut pending, channel, None, text, &[]).is_some()
}

// ---------------------------------------------------------------------------
// The encrypting plugin's hook.

/// Writes the replacement text for a message.
pub(crate) type Sink<'a> = &'a mut dyn FnMut(&str);

/// Turns a message's text into ciphertext. Returns whether it wrote one.
pub(crate) type Prepare = Box<dyn Fn(u64, u64, &str, Sink) -> bool + Send + Sync>;

struct Preparer {
    generation: u64,
    prepare: Prepare,
}

static PREPARER: RwLock<Option<Preparer>> = RwLock::new(None);

/// A file the user attached to a message being sent.
pub(crate) struct File<'a> {
    pub(crate) name: &'a str,
    pub(crate) mime: &'a str,
    pub(crate) data: &'a [u8],
    pub(crate) spoiler: bool,
}

/// A message with attachments, sealed: its envelope, and each encrypted
/// file's name and bytes in the order of the files.
pub(crate) struct Sealed {
    pub(crate) envelope: String,
    pub(crate) files: Vec<(String, Vec<u8>)>,
}

/// Seals a message's text and files: account, channel, text, files.
pub(crate) type SealFiles = Box<dyn Fn(u64, u64, &str, &[File]) -> Option<Sealed> + Send + Sync>;

static SEALER: RwLock<Option<(u64, SealFiles)>> = RwLock::new(None);

/// A message's files, sealed before the message is sent: the plugin's
/// number for them, and each encrypted file's name and bytes.
pub(crate) struct Prepared {
    pub(crate) number: u64,
    pub(crate) files: Vec<(String, Vec<u8>)>,
}

/// The encrypting plugin's hooks for files sealed before their message is
/// sent.
pub(crate) struct FilePreparer {
    /// Seals the files: account, channel, files.
    pub(crate) prepare: Box<dyn Fn(u64, u64, &[File]) -> Option<Prepared> + Send + Sync>,
    /// Writes the envelope of the message they are sent with: account,
    /// channel, the plugin's number for the files, the text.
    pub(crate) finish: Edit,
}

static FILE_PREPARER: RwLock<Option<(u64, FilePreparer)>> = RwLock::new(None);

/// Installs the hooks that seal files ahead of their message; only the
/// plugin that seals attachments may hold them.
pub(crate) fn set_file_preparer(generation: u64, preparer: FilePreparer) -> Result<(), String> {
    if SEALER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|(owner, _)| *owner != generation)
    {
        return Err("only the plugin that seals attachments can seal them ahead".into());
    }
    *FILE_PREPARER.write().unwrap_or_else(PoisonError::into_inner) = Some((generation, preparer));
    Ok(())
}

/// Removes the hooks that seal files ahead, if `generation` installed them,
/// and what they sealed.
pub(crate) fn clear_file_preparer(generation: u64) {
    let mut preparer = FILE_PREPARER.write().unwrap_or_else(PoisonError::into_inner);
    if preparer.as_ref().is_some_and(|(owner, _)| *owner == generation) {
        *preparer = None;
        drop(preparer);
        crate::presealed::clear();
    }
}

pub(crate) fn has_file_preparer() -> bool {
    FILE_PREPARER.read().unwrap_or_else(PoisonError::into_inner).is_some()
}

/// `files` sealed for a message `account` is writing in `channel`, with the
/// generation of the plugin that sealed them.
pub(crate) fn prepare_files(account: u64, channel: u64, files: &[File]) -> Option<(u64, Prepared)> {
    let slot = FILE_PREPARER.read().unwrap_or_else(PoisonError::into_inner);
    let (generation, preparer) = slot.as_ref()?;
    let prepared = (preparer.prepare)(account, channel, files)?;
    (prepared.number != 0 && prepared.files.len() == files.len()).then_some((*generation, prepared))
}

/// The envelope of the message `account` sends in `channel` with the files
/// that plugin `generation` sealed ahead as `number`.
fn finish_files(generation: u64, account: u64, channel: u64, number: u64, text: &str) -> Option<String> {
    let slot = FILE_PREPARER.read().unwrap_or_else(PoisonError::into_inner);
    let (_, preparer) = slot.as_ref().filter(|(owner, _)| *owner == generation)?;
    let mut envelope = String::new();
    let mut sink = |part: &str| envelope.push_str(part);
    ((preparer.finish)(account, channel, number, text, &mut sink) && looks_encrypted(&envelope)).then_some(envelope)
}

/// Makes the sealed copy sent in place of a message forwarded into a
/// protected conversation: account, that conversation, the forwarded
/// message as Discord's JSON object.
pub(crate) type Forward = Box<dyn Fn(u64, u64, &str) -> Option<Sealed> + Send + Sync>;

static FORWARDER: RwLock<Option<(u64, Forward)>> = RwLock::new(None);

/// Installs the plugin hook for forwards into protected conversations;
/// only the plugin that encrypts messages may hold it.
pub(crate) fn set_forwarder(generation: u64, forward: Forward) -> Result<(), String> {
    if PREPARER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|preparer| preparer.generation != generation)
    {
        return Err("only the plugin that encrypts messages can forward into protected conversations".into());
    }
    *FORWARDER.write().unwrap_or_else(PoisonError::into_inner) = Some((generation, forward));
    Ok(())
}

/// Removes the hook for forwards, if `generation` installed it. Forwards
/// into protected conversations are then refused.
pub(crate) fn clear_forwarder(generation: u64) {
    let mut forwarder = FORWARDER.write().unwrap_or_else(PoisonError::into_inner);
    if forwarder.as_ref().is_some_and(|(owner, _)| *owner == generation) {
        *forwarder = None;
    }
}

/// One of the encrypting plugin's hooks for edits of the account's own
/// encrypted messages: account, channel, message, text. Returns whether it
/// wrote its answer.
pub(crate) type Edit = Box<dyn Fn(u64, u64, u64, &str, Sink) -> bool + Send + Sync>;

/// The encrypting plugin's hooks for edits.
pub(crate) struct Editor {
    /// Given a message's envelope, writes the text its editor starts with.
    /// Without it the editor starts with the envelope.
    pub(crate) open: Option<Edit>,
    /// Given a message's new text, writes its new envelope.
    pub(crate) seal: Edit,
}

static EDITOR: RwLock<Option<(u64, Editor)>> = RwLock::new(None);

/// Installs the plugin hooks for edits; only the plugin that encrypts
/// messages may hold them.
pub(crate) fn set_editor(generation: u64, edit: Editor) -> Result<(), String> {
    if PREPARER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|preparer| preparer.generation != generation)
    {
        return Err("only the plugin that encrypts messages can edit them".into());
    }
    *EDITOR.write().unwrap_or_else(PoisonError::into_inner) = Some((generation, edit));
    Ok(())
}

/// Seals an edit that changes which files its message has: account, channel,
/// message, the new text.
pub(crate) type SealEdit = Box<dyn Fn(u64, u64, u64, &str) -> Option<Sealed> + Send + Sync>;

static EDIT_SEALER: RwLock<Option<(u64, SealEdit)>> = RwLock::new(None);

/// Installs the hook for edits that change a message's files; only the
/// plugin that holds the editor may.
pub(crate) fn set_edit_sealer(generation: u64, seal: SealEdit) -> Result<(), String> {
    if EDITOR
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|(owner, _)| *owner != generation)
    {
        return Err("only the plugin that edits messages can change their files".into());
    }
    *EDIT_SEALER.write().unwrap_or_else(PoisonError::into_inner) = Some((generation, seal));
    Ok(())
}

/// Removes that hook, if `generation` installed it. Edits then keep their
/// message's files.
pub(crate) fn clear_edit_sealer(generation: u64) {
    let mut sealer = EDIT_SEALER.write().unwrap_or_else(PoisonError::into_inner);
    if sealer.as_ref().is_some_and(|(owner, _)| *owner == generation) {
        *sealer = None;
    }
}

/// Removes the hooks for edits, if `generation` installed them.
pub(crate) fn clear_editor(generation: u64) {
    clear_edit_sealer(generation);
    let mut editor = EDITOR.write().unwrap_or_else(PoisonError::into_inner);
    if editor.as_ref().is_some_and(|(owner, _)| *owner == generation) {
        *editor = None;
    }
}

/// Installs the plugin hook that seals messages sent with attachments; only
/// the plugin that encrypts messages may hold it.
pub(crate) fn set_sealer(generation: u64, seal: SealFiles) -> Result<(), String> {
    if PREPARER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|preparer| preparer.generation != generation)
    {
        return Err("only the plugin that encrypts messages can seal attachments".into());
    }
    *SEALER.write().unwrap_or_else(PoisonError::into_inner) = Some((generation, seal));
    Ok(())
}

/// Removes the hook that seals attachments, if `generation` installed it.
/// Messages with attachments are then refused in protected conversations.
pub(crate) fn clear_sealer(generation: u64) {
    clear_file_preparer(generation);
    let mut sealer = SEALER.write().unwrap_or_else(PoisonError::into_inner);
    if sealer.as_ref().is_some_and(|(owner, _)| *owner == generation) {
        *sealer = None;
    }
}

/// Installs the plugin hook that encrypts messages; only one plugin may
/// hold it at a time.
pub(crate) fn set_preparer(generation: u64, prepare: Prepare) -> Result<(), String> {
    let mut slot = PREPARER.write().unwrap_or_else(PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|current| current.generation != generation)
    {
        return Err("another plugin already encrypts messages".into());
    }
    *slot = Some(Preparer { generation, prepare });
    Ok(())
}

/// Removes everything a plugin generation installed here.
pub(crate) fn revoke_generation(generation: u64) {
    let mut slot = PREPARER.write().unwrap_or_else(PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|current| current.generation == generation)
    {
        *slot = None;
        AUTHORIZED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
    clear_sealer(generation);
    clear_editor(generation);
    clear_forwarder(generation);
    crate::reveal::revoke_generation(generation);
    crate::projection::revoke_generation(generation);
}

/// Whether a plugin encrypts messages.
pub(crate) fn has_preparer() -> bool {
    PREPARER.read().unwrap_or_else(PoisonError::into_inner).is_some()
}

pub(crate) fn prepare(account: u64, channel: u64, text: &str) -> Option<(u64, String)> {
    let slot = PREPARER.read().unwrap_or_else(PoisonError::into_inner);
    let preparer = slot.as_ref()?;
    let mut output = String::new();
    let mut sink = |part: &str| output.push_str(part);
    (preparer.prepare)(account, channel, text, &mut sink).then_some((preparer.generation, output))
}

// ---------------------------------------------------------------------------
// The body gate.

/// The largest text of Phoenix's read, and the largest message body: far
/// more than anyone writes in a message box, where a protected conversation
/// sets no limit (see `message_limit.rs`).
pub(crate) const LONGEST_TEXT: usize = 64 << 20;

/// A Rust `String`'s fields at `address`: capacity, pointer, length.
pub(crate) fn string_at(address: usize) -> Option<(usize, usize, usize)> {
    let bytes = memory::read(address, 24)?;
    let word = |i: usize| usize::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
    let (capacity, pointer, length) = (word(0), word(1), word(2));
    // Bounded, since the bytes read may be another type entirely: a
    // garbage length must not become a huge allocation.
    (length <= capacity
        && capacity <= LONGEST_TEXT
        && (capacity == 0 || (pointer > 0x10000 && pointer >> 47 == 0)))
        .then_some((capacity, pointer, length))
}

pub(crate) fn text_at(address: usize) -> Option<String> {
    let (_, pointer, length) = string_at(address)?;
    if length == 0 {
        return Some(String::new());
    }
    String::from_utf8(memory::read(pointer, length)?).ok()
}

unsafe extern "C" fn body_gate(out: usize, message: usize, c: usize, d: usize) -> usize {
    if let Some(observers) = OBSERVERS.get() {
        let _ = std::panic::catch_unwind(|| (observers.body)(message));
    }
    let _ = std::panic::catch_unwind(|| guard_body(message));
    // After the guard: what it made of a message with files is not text
    // for anyone to work on.
    let _ = std::panic::catch_unwind(|| crate::send_wait::typed(message));
    let original = BODY.get().expect("installed before use");
    // SAFETY: forwards the original arguments.
    unsafe { original(out, message, c, d) }
}

/// A message without attachments is left to the serialized-body gate, which
/// knows its conversation.
fn guard_body(message: usize) {
    if let Some((list, count)) = attachments_at(message)
        && count > 0
    {
        guard_files(message, list, count);
    }
}

/// The `(pointer, length)` of a message's attachment list.
fn attachments_at(message: usize) -> Option<(usize, usize)> {
    let bytes = memory::read(message + ATTACHMENTS, 24)?;
    let word = |i: usize| usize::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
    let (capacity, pointer, length) = (word(0), word(1), word(2));
    (length <= capacity && length <= protonncord_pcem::attachment::MAX_FILES).then_some((pointer, length))
}

/// A message with attachments. Its drafts' upload reservations say which
/// conversation it is for; in a protected one its text and files are sealed
/// together and the message rewritten to carry the encrypted files, whose
/// upload it leaves after, or its text is emptied so it is refused.
fn guard_files(message: usize, list: usize, count: usize) {
    let entries: Vec<usize> = (0..count).map(|index| list + index * ATTACHMENT).collect();
    let read = |field: usize| entries.iter().map(|&entry| text_at(entry + field)).collect::<Option<Vec<_>>>();
    let (Some(names), Some(uploaded)) = (read(FILENAME), read(UPLOADED_FILENAME)) else {
        // The transport gate still refuses it in a protected conversation.
        return log("send", "WARN", "cannot read the names of a message's attachments");
    };
    let Some(crate::drafts::Claimed { channel, held, files, slots }) = crate::drafts::claim(&uploaded) else {
        return;
    };
    if held && !policy::channel_protected(channel) {
        return match hook_files(channel, &entries, &names, files, slots) {
            Ok(0) => {}
            Ok(count) => log("send", "INFO", &format!("uploaded {count} file(s) of a message as the upload hooks left them")),
            Err(error) => {
                log("send", "WARN", &format!("cannot upload the files of a message as the upload hooks left them: {error}"))
            }
        };
    }
    let started = Instant::now();
    match encrypt_files(message, channel, &entries, (&names, &uploaded), files) {
        Ok(size) => log(
            "send",
            "INFO",
            &format!(
                "encrypted a message with {count} attachment(s) to a protected conversation ({size} bytes) in {} ms",
                started.elapsed().as_millis()
            ),
        ),
        Err(error) => {
            clear(message + content());
            log("send", "WARN", &format!("refused a message with attachments to a protected conversation: {error}"));
        }
    }
}

/// The files of a message held for upload hooks: each is given to the
/// hooks, uploaded under the name they leave, and the message's entry
/// rewritten to carry it. An attachment that was not held is left as
/// Phoenix uploaded it. Should Discord reserve no new uploads, the files go
/// to `slots`, those Phoenix reserved: a message never names a file that is
/// not there. Returns how many were uploaded.
fn hook_files(
    channel: u64,
    entries: &[usize],
    names: &[String],
    files: Vec<Option<crate::drafts::File>>,
    mut slots: Vec<Option<crate::drafts::Slot>>,
) -> Result<usize, String> {
    let from = sender(channel);
    let account = from.unwrap_or(0);
    let mut hooked = Vec::new();
    for (index, data) in files.into_iter().enumerate() {
        let Some(data) = data else { continue };
        let entry = entries[index];
        let mime = mime_of(entry, &data);
        let spoiler = memory::read(entry + SPOILER, 1).is_some_and(|flag| flag[0] == 1);
        let file = crate::uploads::Upload { name: &names[index], mime: &mime, bytes: &data, spoiler };
        hooked.push((index, crate::uploads::run(account, channel, &file)));
    }
    if hooked.is_empty() {
        return Ok(0);
    }
    let files: Vec<(String, Vec<u8>)> =
        hooked.iter().map(|(_, file)| (file.name.clone(), file.bytes.clone())).collect();
    let uploaded = match crate::drafts::upload(crate::session::account_in(polling_future()), channel, &files) {
        Ok(uploaded) => uploaded,
        Err(error) => {
            let reserved = hooked.iter().map(|(index, _)| slots[*index].take()).collect::<Option<Vec<_>>>();
            let reserved = reserved.ok_or_else(|| error.clone())?;
            log("send", "WARN", &format!("the files of a message go where Phoenix reserved: {error}"));
            crate::drafts::upload_to(reserved, files)?
        }
    };
    for ((index, file), uploaded) in hooked.iter().zip(uploaded) {
        let entry = entries[*index];
        if !replace(entry + FILENAME, &file.name) || !replace(entry + UPLOADED_FILENAME, &uploaded) {
            return Err("cannot write an attachment's names".into());
        }
        if file.contents_changed {
            // SAFETY: a field of an uploaded attachment in the message being
            // built; an absent optional string leaves its old buffer unused.
            unsafe { *((entry + CONTENT_TYPE) as *mut usize) = ABSENT };
        }
    }
    Ok(hooked.len())
}

/// A file's type: from its first bytes, else as Phoenix gave it.
fn mime_of(entry: usize, data: &[u8]) -> String {
    mime_for(data, || match memory::read_usize(entry + CONTENT_TYPE) {
        Some(ABSENT) | None => String::new(),
        Some(_) => text_at(entry + CONTENT_TYPE).unwrap_or_default(),
    })
}

/// A file's type: from its first bytes, else as it is declared.
pub(crate) fn mime_for(data: &[u8], declared: impl FnOnce() -> String) -> String {
    sniff(data).map_or_else(declared, str::to_owned)
}

/// Whether files of these sizes can be sent encrypted in one message.
pub(crate) fn sizes_fit(mut sizes: impl Iterator<Item = usize>) -> bool {
    sizes
        .try_fold(0usize, |total, size| total.checked_add(size).filter(|_| size > 0))
        .is_some_and(|total| total <= protonncord_pcem::attachment::LIMIT)
}

/// The type of an uploaded file, from its first bytes: Phoenix may have
/// converted an image to another format than its name says.
fn sniff(data: &[u8]) -> Option<&'static str> {
    if let Some(mime) = protonncord_pcem::attachment::iso_media_mime(data) {
        return Some(mime);
    }
    let signatures: [(&[u8], usize, &str); 7] = [
        (b"\x89PNG\r\n\x1a\n", 0, "image/png"),
        (b"\xff\xd8\xff", 0, "image/jpeg"),
        (b"GIF8", 0, "image/gif"),
        (b"WEBP", 8, "image/webp"),
        (b"BM", 0, "image/bmp"),
        (b"\x1a\x45\xdf\xa3", 0, "video/webm"),
        (b"%PDF", 0, "application/pdf"),
    ];
    signatures
        .iter()
        .find(|(magic, at, _)| data.get(*at..at + magic.len()) == Some(*magic))
        .map(|(_, _, mime)| *mime)
}

fn encrypt_files(
    message: usize,
    channel: u64,
    entries: &[usize],
    (names, uploaded): (&[String], &[String]),
    files: Vec<Option<crate::drafts::File>>,
) -> Result<usize, String> {
    let account = sender(channel).ok_or(SESSION_UNAVAILABLE)?;
    if !policy::channel_protected(channel) {
        return Err("the files were added in a protected conversation that no longer is".into());
    }
    let text = text_at(message + content()).ok_or("cannot read the message text")?;
    let data = files
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or("an attachment's upload did not reach the loopback server")?;
    if !sizes_fit(data.iter().map(|bytes| bytes.len())) {
        return Err("attachments must be between 1 byte and 500 MiB".into());
    }
    let attached: Vec<Attached> = (0..entries.len())
        .map(|index| Attached {
            uploaded: uploaded[index].clone(),
            name: names[index].clone(),
            mime: mime_of(entries[index], &data[index]),
            spoiler: memory::read(entries[index] + SPOILER, 1).is_some_and(|flag| flag[0] == 1),
        })
        .collect();
    let size = data.iter().map(|bytes| bytes.len()).sum();
    let Sending { generation, envelope, files, transfer } = match finish_ahead(account, channel, &text, &attached) {
        Some(sending) => sending,
        None => seal_now(account, channel, &text, &attached, &data)?,
    };
    drop(data);
    let current = SEALER.read().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(owner, _)| *owner);
    let written = if current == Some(generation) {
        write_sealed(message, entries, &envelope, &files)
    } else {
        Err("the encrypting plugin changed during the send".into())
    };
    if let Err(error) = written {
        if let Some(transfer) = transfer {
            transfer.abandon();
        }
        return Err(error);
    }
    authorize(channel, None, &envelope, files, transfer);
    Ok(size)
}

/// Makes the message at `message` the one `envelope` was sealed for, its
/// attachments at `entries` the encrypted `files` (name, name of upload). A
/// file more than it has entries for is the text's, and is named once the
/// message is serialized ([`with_text_file`]).
fn write_sealed(message: usize, entries: &[usize], envelope: &str, files: &[(String, String)]) -> Result<(), String> {
    if !replace(message + content(), envelope) {
        return Err("cannot write the encrypted text".into());
    }
    for (&entry, (name, uploaded)) in entries.iter().zip(files) {
        if !replace(entry + FILENAME, name) || !replace(entry + UPLOADED_FILENAME, uploaded) {
            return Err("cannot write an encrypted attachment".into());
        }
        // SAFETY: fields of an uploaded attachment in the message being
        // built; an absent optional string leaves its old buffer unused.
        unsafe {
            *((entry + DESCRIPTION) as *mut usize) = ABSENT;
            *((entry + CONTENT_TYPE) as *mut usize) = ABSENT;
            *((entry + SPOILER) as *mut u8) = NO_FLAG;
        }
    }
    Ok(())
}

/// A message, sealed: its envelope, each encrypted file's name and the name
/// of its upload, and that upload, which may not be done.
pub(crate) struct Sending {
    pub(crate) generation: u64,
    pub(crate) envelope: String,
    files: Vec<(String, String)>,
    /// None for a message without files.
    pub(crate) transfer: Option<Arc<Transfer>>,
}

/// The message `account` sends in `channel` with files that were sealed
/// while it was written: only its text is left to seal.
fn finish_ahead(account: u64, channel: u64, text: &str, attached: &[Attached]) -> Option<Sending> {
    let ahead = crate::presealed::take(account, channel, attached)?;
    let fits = ahead.sealed.len() == attached.len();
    let envelope =
        if fits { finish_files(ahead.generation, account, channel, ahead.number, text) } else { None };
    let Some(envelope) = envelope else {
        ahead.transfer.abandon();
        return None;
    };
    Some(Sending { generation: ahead.generation, envelope, files: ahead.sealed, transfer: Some(ahead.transfer) })
}

/// The message `account` sends in `channel`, `text` and no files. A text
/// the encryptor makes no envelope of is given to the file sealer: one too
/// long goes as an encrypted file, whose upload is started.
pub(crate) fn seal_message(account: u64, channel: u64, text: &str) -> Result<Sending, String> {
    match prepare(account, channel, text) {
        Some((generation, envelope)) => Ok(Sending { generation, envelope, files: Vec::new(), transfer: None }),
        None => seal_now(account, channel, text, &[], &[]),
    }
}

/// The message `account` sends in `channel`, its text and files sealed now
/// and the upload started.
fn seal_now(
    account: u64,
    channel: u64,
    text: &str,
    attached: &[Attached],
    data: &[crate::drafts::File],
) -> Result<Sending, String> {
    let files: Vec<File> = attached
        .iter()
        .zip(data)
        .map(|(file, data)| File { name: &file.name, mime: &file.mime, data, spoiler: file.spoiler })
        .collect();
    let (generation, sealed) = {
        let slot = SEALER.read().unwrap_or_else(PoisonError::into_inner);
        let (generation, seal) = slot.as_ref().ok_or("no plugin seals attachments")?;
        (*generation, seal(account, channel, text, &files).ok_or("Secure Messaging refused the message")?)
    };
    // A text that does not fit in the envelope is one more file.
    let expected = attached.len().max(1)..=(attached.len() + 1).min(protonncord_pcem::attachment::MAX_FILES);
    if !expected.contains(&sealed.files.len()) || !looks_encrypted(&sealed.envelope) {
        return Err("Secure Messaging returned an invalid sealed message".into());
    }
    start_upload(generation, account, channel, sealed)
}

/// Has Discord say where the files of `sealed` go, and starts uploading
/// them.
fn start_upload(generation: u64, account: u64, channel: u64, sealed: Sealed) -> Result<Sending, String> {
    if sealed.files.is_empty() {
        return Ok(Sending { generation, envelope: sealed.envelope, files: Vec::new(), transfer: None });
    }
    let slots = crate::drafts::reserve(Some(account), channel, &sealed.files)?;
    let files = sealed.files.iter().zip(&slots).map(|((name, _), slot)| (name.clone(), slot.uploaded.clone())).collect();
    Ok(Sending { generation, envelope: sealed.envelope, files, transfer: Some(Transfer::start(slots, sealed.files)) })
}

/// Erases the text of the `String` at `address` and empties it.
fn clear(address: usize) {
    if let Some((_, pointer, length)) = string_at(address) {
        // SAFETY: the String's buffer is writable for its length, and length 0
        // keeps it valid.
        unsafe {
            if length > 0 {
                std::ptr::write_bytes(pointer as *mut u8, 0, length);
            }
            *((address + 16) as *mut usize) = 0;
        }
    }
}

/// Replaces the `String` at `address` with `text`, in place if it fits,
/// otherwise in a new buffer from Phoenix's allocator. The old text is
/// erased. False if it is left as it was.
pub(crate) fn replace(address: usize, text: &str) -> bool {
    let Some((capacity, pointer, length)) = string_at(address) else {
        return false;
    };
    // SAFETY: the String's buffer is writable for its capacity; a new buffer
    // comes from Phoenix's own allocator, which frees it later.
    unsafe {
        let fits = text.len() <= capacity;
        let buffer = if fits { None } else { settings::phoenix_alloc(text.len()) };
        if !fits && buffer.is_none() {
            return false;
        }
        if length > 0 {
            std::ptr::write_bytes(pointer as *mut u8, 0, length);
        }
        let Some(buffer) = buffer else {
            std::ptr::copy_nonoverlapping(text.as_ptr(), pointer as *mut u8, text.len());
            *((address + 16) as *mut usize) = text.len();
            return true;
        };
        std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, text.len());
        // The old buffer is left erased; freeing it needs Phoenix's
        // deallocator, which is not located.
        *(address as *mut usize) = text.len();
        *((address + 8) as *mut usize) = buffer as usize;
        *((address + 16) as *mut usize) = text.len();
    }
    true
}

// ---------------------------------------------------------------------------
// The transport gate.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// Creating a message in a conversation, or editing the one named.
    Message(u64, Option<u64>),
    /// Reserving an upload.
    Upload(u64),
}

/// The conversation a route sends content into, if any.
fn route(path: &str) -> Option<Route> {
    let path = path.split('?').next()?;
    let mut parts = path.trim_start_matches('/').split('/');
    if parts.next()? != "channels" {
        return None;
    }
    let channel = parts.next()?.parse().ok()?;
    match (parts.next(), parts.next(), parts.next()) {
        (Some("messages"), None, None) => Some(Route::Message(channel, None)),
        (Some("messages"), Some(id), None) => Some(Route::Message(channel, Some(id.parse().ok()?))),
        (Some("attachments"), None, None) => Some(Route::Upload(channel)),
        _ => None,
    }
}

/// An add/remove of our own reaction. This is only a local redraw hint.
/// Phoenix adds with `/reactions/{emoji}/@me?type=…` and removes with
/// `/reactions/{emoji}/{burst}/@me?burst=…`, `{burst}` 0 or 1. The emoji
/// can be Unicode or a custom name and ID, with either encoded.
fn reaction_target(path: &str) -> Option<(u64, u64)> {
    let path = path.split('?').next()?;
    let (channel, rest) = path.strip_prefix("/channels/")?.split_once("/messages/")?;
    let (message, rest) = rest.split_once("/reactions/")?;
    let (emoji, user) = rest.split_once('/')?;
    let user = match user.split_once('/') {
        Some((burst, user)) if !burst.is_empty() && burst.bytes().all(|byte| byte.is_ascii_digit()) => user,
        Some(_) => return None,
        None => user,
    };
    if emoji.is_empty() || !matches!(user, "@me" | "%40me") {
        return None;
    }
    let id = |s: &str| s.parse::<u64>().ok().filter(|&n| n != 0);
    Some((id(channel)?, id(message)?))
}

/// The text at a pointer and length, if it can be a request's route.
fn path_at(pointer: usize, length: usize) -> Option<String> {
    if pointer < 0x10000 || pointer >> 47 != 0 || !(1..=2048).contains(&length) {
        return None;
    }
    if memory::read(pointer, 1)?[0] != b'/' {
        return None;
    }
    String::from_utf8(memory::read(pointer, length)?).ok()
}

/// What may be the route of the request being serialized or built on this
/// thread, likeliest first. Phoenix keeps the route in the REST executor's
/// future, not in the request description; where a caller kept its own copy
/// just past the description is read too, in case the executor's future is
/// not known.
pub(crate) fn request_paths(request: usize) -> Vec<String> {
    let mut paths: Vec<String> = route_buffers(request).into_iter().map(|(_, path)| path).collect();
    paths.dedup();
    paths
}

/// The executor future being polled on this thread, or 0.
pub(crate) fn polling_future() -> usize {
    POLLING.try_with(Cell::get).unwrap_or(0)
}

/// Where each of [`request_paths`] is kept, with the path: the buffer the
/// executor's future or the description points at.
pub(crate) fn route_buffers(request: usize) -> Vec<(usize, String)> {
    let mut found = future_routes(POLLING.try_with(Cell::get).unwrap_or(0));
    if let (Some(pointer), Some(length)) = (
        memory::read_usize(request + ROUTE + 8),
        memory::read_usize(request + ROUTE + 16),
    ) {
        found.extend(path_at(pointer, length).map(|path| (pointer, path)));
    }
    found
}

/// The routes kept in the executor's future at `future`, with where each
/// is kept.
fn future_routes(future: usize) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    if future != 0
        && let Some(bytes) = memory::read(future, FUTURE_WINDOW)
    {
        let pair = |offset: usize| {
            let word = |at: usize| usize::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
            let pointer = word(offset);
            path_at(pointer, word(offset + 8)).map(|path| (pointer, path))
        };
        found.extend(FUTURE_ROUTES.into_iter().filter_map(pair));
        if found.is_empty() {
            // Another build's future: any route in it is checked.
            found.extend((0..=FUTURE_WINDOW - 16).step_by(8).filter_map(pair));
        }
    }
    found
}


/// The protected conversation a request sends content into, from any of
/// its possible routes.
fn protected_route(request: usize) -> Result<Option<Route>, Unrouted> {
    protected_route_from_paths(&request_paths(request))
}

fn protected_route_from_paths(paths: &[String]) -> Result<Option<Route>, Unrouted> {
    if paths.is_empty() {
        return Err(Unrouted);
    }
    Ok(paths.iter().filter_map(|path| route(path)).find(|route| {
        let (Route::Message(channel, _) | Route::Upload(channel)) = *route;
        policy::channel_protected(channel)
    }))
}

/// No route of a request could be read.
struct Unrouted;

/// Only these serialized fields can cross the protected message boundary.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtectedBody {
    content: Option<String>,
    #[serde(rename = "nonce")]
    _nonce: Option<DecimalId>,
    message_reference: Option<Reply>,
    #[serde(rename = "allowed_mentions")]
    _allowed_mentions: Option<Mentions>,
    #[serde(rename = "tts")]
    _tts: Option<bool>,
    #[serde(rename = "enforce_nonce")]
    _enforce_nonce: Option<bool>,
    #[serde(rename = "flags")]
    _flags: Option<u64>,
    #[serde(rename = "mobile_network_type")]
    _mobile_network_type: Option<NetworkType>,
    #[serde(rename = "activity")]
    _activity: Option<()>,
    #[serde(rename = "application_id")]
    _application_id: Option<DecimalId>,
    #[serde(rename = "poll")]
    _poll: Option<()>,
    attachments: Option<Vec<SentFile>>,
    #[serde(rename = "files")]
    _files: Option<Vec<Empty>>,
    #[serde(rename = "sticker_ids")]
    _stickers: Option<Vec<Empty>>,
    #[serde(rename = "components")]
    _components: Option<Vec<Empty>>,
    #[serde(rename = "embeds")]
    _embeds: Option<Vec<Empty>>,
    #[serde(rename = "message_snapshots")]
    _snapshots: Option<Vec<Empty>>,
}

#[derive(serde::Deserialize)]
enum Empty {}

/// An attachment of a protected message: an encrypted upload's names, or
/// only the id of one an edited message keeps.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SentFile {
    #[serde(rename = "id")]
    _id: DecimalId,
    filename: Option<String>,
    uploaded_filename: Option<String>,
    #[serde(rename = "is_clip")]
    _clip: Option<bool>,
    #[serde(rename = "is_thumbnail")]
    _thumbnail: Option<bool>,
}

/// Phoenix sends its network type as a number or a short word such as
/// `"unknown"`; free text never fits.
#[derive(serde::Deserialize)]
#[serde(try_from = "serde_json::Value")]
struct NetworkType;

impl TryFrom<serde_json::Value> for NetworkType {
    type Error = &'static str;
    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        if value.is_u64()
            || value.as_str().is_some_and(|s| {
                (1..=32).contains(&s.len())
                    && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        {
            Ok(Self)
        } else {
            Err("invalid network type")
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(try_from = "serde_json::Value")]
struct DecimalId;

impl TryFrom<serde_json::Value> for DecimalId {
    type Error = &'static str;
    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        if value.is_u64()
            || value.as_str().is_some_and(|s| {
                !s.is_empty()
                    && s.len() <= 20
                    && s.bytes().all(|b| b.is_ascii_digit())
                    && s.parse::<u64>().is_ok()
            })
        {
            Ok(Self)
        } else {
            Err("invalid numeric message field")
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    #[serde(rename = "type")]
    kind: Option<u8>,
    #[serde(rename = "message_id")]
    _message_id: DecimalId,
    #[serde(rename = "channel_id")]
    _channel_id: Option<DecimalId>,
    #[serde(rename = "guild_id")]
    _guild_id: Option<DecimalId>,
    #[serde(rename = "fail_if_not_exists")]
    _fail: Option<bool>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Mentions {
    #[serde(rename = "replied_user")]
    _replied_user: Option<bool>,
    #[serde(rename = "users")]
    _users: Option<Vec<DecimalId>>,
    #[serde(rename = "roles")]
    _roles: Option<Vec<DecimalId>>,
    #[serde(rename = "parse")]
    _parse: Option<Vec<MentionKind>>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum MentionKind {
    Users,
    Roles,
    Everyone,
}

#[cfg(test)]
fn body_allowed(route: &Route, body: &[u8]) -> bool {
    body_verdict(route, body).is_ok()
}

/// Why a body may not cross into a protected conversation, if it may not.
fn body_verdict(route: &Route, body: &[u8]) -> Result<(), &'static str> {
    if body.is_empty() {
        return Ok(());
    }
    let Route::Message(channel, edited) = *route else {
        return Err("uploads are not allowed");
    };
    let message = serde_json::from_slice::<ProtectedBody>(body)
        .map_err(|_| "the body has fields a protected message may not carry")?;
    if message
        .message_reference
        .and_then(|r| r.kind)
        .is_some_and(|k| k != 0)
    {
        return Err("forwards are not allowed");
    }
    let mut attachments = message.attachments.unwrap_or_default();
    if edited.is_some() && attachments.iter().all(|file| file.filename.is_none() && file.uploaded_filename.is_none()) {
        // An edit keeps the message's encrypted files by their ids, or was
        // sealed with others to have in their place.
        attachments.clear();
    }
    let files: Vec<(String, String)> = attachments
        .into_iter()
        .map(|file| file.filename.zip(file.uploaded_filename))
        .collect::<Option<_>>()
        .ok_or("an attachment is not an encrypted upload")?;
    let content = match message.content.as_deref() {
        // Its text and files are left alone.
        None if files.is_empty() => return Ok(()),
        // Emptying the text would destroy the envelope of a message with
        // files.
        Some("") if edited.is_some() => return Err("an edit may not empty the message"),
        Some("") if files.is_empty() => return Ok(()),
        content => content.unwrap_or(""),
    };
    if !looks_encrypted(content) {
        return Err("the text is not encrypted");
    }
    match consume(channel, edited, content, &files) {
        // Usually done: the files were uploaded while the message was
        // written, or its request was kept waiting for them.
        Some(Some(transfer)) => transfer.wait().map_err(|error| {
            log("send", "WARN", &format!("an encrypted file could not be uploaded: {error}"));
            "an encrypted file could not be uploaded"
        }),
        Some(None) => Ok(()),
        None if edited.is_some() => Err("the encrypted text was not authorized for this edit"),
        None => Err("the encrypted text was not authorized for this send"),
    }
}

/// A JSON body's top-level field names, for diagnosing refusals; no values.
pub(crate) fn field_names(body: &[u8]) -> String {
    match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(serde_json::Value::Object(fields)) => fields.keys().cloned().collect::<Vec<_>>().join(","),
        _ => "not a JSON object".into(),
    }
}

unsafe extern "C" fn transport_gate(
    out: usize,
    client: usize,
    request: usize,
    flag: usize,
    bare: usize,
) -> usize {
    if let Some(observers) = OBSERVERS.get() {
        let _ = std::panic::catch_unwind(|| (observers.before_request)(request));
    }
    let changed = std::panic::catch_unwind(|| crate::requests::apply(request)).ok().flatten();
    // Held before the build where the description holds the body, so the
    // request is built with the names already changed.
    let held = std::panic::catch_unwind(|| hold_uploads(request, Stage::Description, 0)).unwrap_or(true);
    let original = REST.get().expect("installed before use");
    // SAFETY: forwards the original arguments, all five: a builder left
    // to find its fifth on the stack builds a request without the
    // account's authorization now and then, which Discord answers 401.
    let result = unsafe { original(out, client, request, flag, bare) };
    if let Some(changed) = changed {
        let _ = std::panic::catch_unwind(|| crate::requests::after(out, changed));
    }
    let _ = std::panic::catch_unwind(|| crate::session::observe(client));
    let _ = std::panic::catch_unwind(|| {
        let several = crate::session::several();
        if several || policy::any_protected() {
            let paths = request_paths(request);
            if several {
                crate::session::note(client, &paths);
            }
            crate::session::expect_message(client, &paths);
            crate::drafts::removed(&paths);
        }
    });
    let _ = std::panic::catch_unwind(|| guard_request(out, request));
    if !held {
        let _ = std::panic::catch_unwind(|| hold_uploads(request, Stage::Built, out));
    }
    if let Some(observers) = OBSERVERS.get() {
        let _ = std::panic::catch_unwind(|| (observers.after_request)(out, request));
    }
    result
}

/// A request whose route cannot be read at all: Phoenix changed under the
/// gates. While any conversation is protected, no message leaves with text
/// that is not ciphertext.
fn guard_unrouted(out: usize) {
    if !policy::any_protected() {
        return;
    }
    let Some((pointer, length)) = find_json_body(out) else { return };
    let plain = memory::read(pointer, length).is_none_or(|bytes| unrouted_plain(&bytes));
    if plain {
        // SAFETY: as in `guard_request`.
        unsafe { std::ptr::write_bytes(pointer as *mut u8, b' ', length) };
        log(
            "send",
            "ERROR",
            &format!("blanked a {length}-byte message request whose route could not be read"),
        );
    }
}

/// Whether a body whose route is unknown could put anything but ciphertext
/// in a conversation: text that is not an envelope, or files or a forward
/// without one.
fn unrouted_plain(body: &[u8]) -> bool {
    let Ok(body) = serde_json::from_slice::<serde_json::Value>(body) else { return true };
    let filled = |key: &str| body.get(key).is_some_and(|list| list.as_array().is_none_or(|list| !list.is_empty()));
    let forward = body.get("message_reference").is_some_and(|reference| {
        reference.get("type").is_some_and(|kind| kind.as_u64() != Some(0))
    });
    match body.get("content").map(serde_json::Value::as_str) {
        Some(Some(text)) if looks_encrypted(text) => false,
        Some(Some("")) | None => filled("attachments") || filled("files") || forward,
        Some(_) => true,
    }
}

/// Where an upload reservation's JSON body is looked for. Which of them
/// holds it differs from request to request, so each is tried, and a body
/// seen at more than one is held once (`crate::drafts::hold`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The request's description, before it is built.
    Description,
    /// The body the request body serializer wrote, at `out`.
    Serialized,
    /// Within a few pointers of the built request at `out`.
    Built,
}

/// An upload reservation outside protected conversations while a plugin
/// has an upload hook: its files are held on the loopback server until the
/// message is sent (see `crate::drafts`). True when nothing is left to do
/// for this request at a later stage.
fn hold_uploads(request: usize, stage: Stage, out: usize) -> bool {
    if !crate::uploads::any() || EXECUTOR.get().is_none() {
        return true;
    }
    let paths = request_paths(request);
    let Some(channel) = paths.iter().find_map(|path| match route(path) {
        Some(Route::Upload(channel)) => Some(channel),
        _ => None,
    }) else {
        // Removing a draft is about an attachment too, by its name.
        let reserves = |path: &String| path.contains("/attachments") && !path.starts_with("/attachments/");
        if stage == Stage::Description && paths.iter().any(reserves) {
            log("send", "WARN", "an upload reservation's route was not understood; its files are not held");
        }
        return true;
    };
    // Protected drafts are the transport gate's.
    if policy::channel_protected(channel) {
        return true;
    }
    let found = match stage {
        Stage::Description => crate::requests::body(request),
        Stage::Serialized => serialized_body(out).map(|(_, pointer, length)| (pointer, length)),
        Stage::Built => find_json_body(out),
    };
    let Some((pointer, length)) = found else { return false };
    let Some(mut body) = memory::read(pointer, length) else { return false };
    let names = crate::drafts::file_names(&body);
    if crate::drafts::held_already(&body, &names) {
        return true;
    }
    let held = crate::drafts::hold(channel, &mut body);
    if held == 0 {
        let files = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|request| request["files"].as_array().cloned())
            .unwrap_or_default();
        // Files too large for the hooks upload as they are.
        let large = |file: &serde_json::Value| {
            file["file_size"].as_u64().is_some_and(|size| size as usize > protoncord_phoenix_api::MAX_UPLOAD_FILE)
        };
        if files.is_empty() || !files.iter().all(large) {
            // Field names only: never a file's name.
            let fields = files
                .first()
                .and_then(|file| file.as_object().map(|file| file.keys().cloned().collect::<Vec<_>>().join(",")))
                .unwrap_or_else(|| field_names(&body));
            log("send", "WARN", &format!("an upload reservation held no files for upload hooks (fields: {fields})"));
        }
        return true;
    }
    // Names keep their length, so the body does too.
    let at = match stage {
        Stage::Description => "before the request is built",
        Stage::Serialized => "as its body is written",
        Stage::Built => "once the request is built",
    };
    match crate::requests::write_heap(pointer, &body) {
        Ok(()) => log(
            "send",
            "INFO",
            &format!("holds {held} draft file(s) for upload hooks until the message is sent, {at}"),
        ),
        Err(why) => log("send", "WARN", &format!("cannot hold an upload reservation's files {at}: {why}")),
    }
    true
}

fn guard_request(out: usize, request: usize) {
    // A request the serialized-body gate settled has nothing left to find:
    // a search by content can then only come upon another request's JSON.
    let settled = take_settled();
    let paths = request_paths(request);
    let route = match protected_route_from_paths(&paths) {
        Ok(Some(route)) => route,
        Ok(None) => {
            // Phoenix has already changed the reaction locally. Its message
            // can keep both its original address and encrypted text.
            if let Some((channel, message)) = paths.iter().find_map(|path| reaction_target(path)) {
                crate::projection::reaction_changed(channel, message);
            }
            return;
        }
        Err(Unrouted) if settled.is_some() => return,
        Err(Unrouted) => return guard_unrouted(out),
    };
    match settled {
        // A history load brings envelopes to show decrypted.
        Some(false) => return crate::reveal::schedule(),
        Some(true) => return,
        None => {}
    }
    let Some((pointer, length)) = find_json_body(out) else {
        // Bodiless requests (history, deletes) carry nothing to check, but a
        // history load brings envelopes to show decrypted.
        crate::reveal::schedule();
        return;
    };
    if length == 0 {
        return;
    }
    let Some(bytes) = memory::read(pointer, length) else {
        return log("send", "ERROR", "cannot read a request body to a protected conversation");
    };
    if was_checked(&bytes) {
        return;
    }
    if let Route::Upload(channel) = route
        && EXECUTOR.get().is_some()
    {
        // SAFETY: the buffer was just read and confirmed to be the request's
        // JSON body, writable heap memory for its length; names keep theirs.
        let body = unsafe { std::slice::from_raw_parts_mut(pointer as *mut u8, length) };
        if crate::drafts::disguise(channel, body) {
            return log("send", "INFO", "reserved an upload for a draft in a protected conversation under a random name");
        }
    }
    let Err(reason) = body_verdict(&route, &bytes) else {
        return log(
            "send",
            "INFO",
            &format!("checked a {length}-byte request to a protected conversation"),
        );
    };
    let fields = field_names(&bytes);
    // SAFETY: the buffer was just read and confirmed to be the request's JSON
    // body, which is writable heap memory for its length.
    unsafe { std::ptr::write_bytes(pointer as *mut u8, b' ', length) };
    log(
        "send",
        "WARN",
        &format!(
            "blanked a {length}-byte request to a protected conversation: {reason} (fields: {fields})"
        ),
    );
}

// ---------------------------------------------------------------------------
// The edit gate.

unsafe extern "C" fn serializer_gate(out: usize, value: usize, request: usize, d: usize) -> usize {
    let _ = std::panic::catch_unwind(|| guard_edit(value, request));
    let original = SERIALIZER.get().expect("installed before use");
    // SAFETY: forwards the original arguments.
    let result = unsafe { original(out, value, request, d) };
    if let Some(observers) = OBSERVERS.get() {
        let _ = std::panic::catch_unwind(|| (observers.serialized)(out, value, request));
    }
    if std::panic::catch_unwind(|| guard_serialized(out, value, request)).is_err() {
        let _ = std::panic::catch_unwind(|| stop(request, "its check failed"));
    }
    settle_request(has_body(value));
    let _ = std::panic::catch_unwind(|| run_send_hooks(out, request));
    let _ = std::panic::catch_unwind(|| hold_uploads(request, Stage::Serialized, out));
    result
}

// ---------------------------------------------------------------------------
// The serialized-body gate.

/// Bodies the serialized-body gate passed, by digest. The transport gate
/// leaves them alone: a second check would find the body's authorization
/// spent and refuse it.
static CHECKED: Mutex<VecDeque<([u8; 32], Instant)>> = Mutex::new(VecDeque::new());

fn mark_checked(body: &[u8]) {
    let mut checked = CHECKED.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    checked.retain(|(_, expires)| *expires > now);
    if checked.len() >= 256 {
        checked.pop_front();
    }
    checked.push_back((Sha256::digest(body).into(), now + Duration::from_secs(120)));
}

/// Whether the serialized-body gate passed exactly these bytes; once.
fn was_checked(body: &[u8]) -> bool {
    let mut checked = CHECKED.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    checked.retain(|(_, expires)| *expires > now);
    let digest: [u8; 32] = Sha256::digest(body).into();
    let found = checked.iter().position(|(passed, _)| *passed == digest);
    found.is_some_and(|index| checked.remove(index).is_some())
}

/// The requests whose bodies the serialized-body gate has settled and the
/// builder has not built yet: the executor future of each, and whether it
/// has a body.
static SETTLED: Mutex<VecDeque<(usize, bool)>> = Mutex::new(VecDeque::new());

/// Notes that the request of the executor future on this thread passed the
/// serialized-body gate: let go, sealed, blanked or stopped there.
fn settle_request(body: bool) {
    let future = polling_future();
    if future == 0 {
        return;
    }
    let mut settled = SETTLED.lock().unwrap_or_else(PoisonError::into_inner);
    settled.retain(|&(other, _)| other != future);
    if settled.len() >= 256 {
        settled.pop_front();
    }
    settled.push_back((future, body));
}

/// Whether the serialized-body gate settled the request being built on
/// this thread, and if so whether it has a body. The transport gate then
/// leaves it alone: its body was checked where Phoenix put it, and a
/// request without one has none to find. On 2498 the search by content
/// found, for a history load, the JSON of another request and blanked it.
fn take_settled() -> Option<bool> {
    let future = polling_future();
    let mut settled = SETTLED.lock().unwrap_or_else(PoisonError::into_inner);
    let index = settled.iter().position(|&(other, _)| other == future && future != 0)?;
    settled.remove(index).map(|(_, body)| body)
}

/// Whether the serializer was given a body to write: requests without one
/// (history, a delete) have no value, or a null.
fn has_body(value: usize) -> bool {
    value != 0 && memory::read_usize(value) != Some(VALUE_NULL)
}

/// Sends a request into a protected conversation nowhere: its body could
/// not be checked or blanked, so it cannot be let go as it is.
fn stop(request: usize, why: &str) {
    let paths: BTreeSet<String> = request_paths(request).into_iter().filter(|path| route(path).is_some()).collect();
    let mut stopped = !paths.is_empty();
    for path in &paths {
        stopped &= crate::requests::stop_route(request, path, &[path.as_str()]).is_ok();
    }
    let what = if stopped { "stopped" } else { "CANNOT STOP" };
    log("send", "ERROR", &format!("{what} a request to a protected conversation: {why}"));
}

/// Overwrites a body that may not leave with spaces, which Discord refuses.
fn blank(request: usize, pointer: usize, length: usize) {
    if crate::requests::write_heap(pointer, &vec![b' '; length]).is_err() {
        stop(request, "its body cannot be blanked");
    }
}

/// A request's body once Phoenix has serialized it, before the request is
/// built. What it would carry into a protected conversation is settled
/// here, where the body is always found: a draft's upload reservation goes
/// out under a random name, a forward as an encrypted copy, and anything
/// else that is not what the gates sealed is blanked.
fn guard_serialized(out: usize, value: usize, request: usize) {
    let route = match protected_route(request) {
        Ok(Some(route)) => route,
        Ok(None) => return,
        Err(Unrouted) => return guard_unrouted_serialized(out, request),
    };
    let Some((at, pointer, length)) = serialized_body(out) else {
        if has_body(value) {
            stop(request, "its body cannot be found");
        }
        return;
    };
    let Some(bytes) = memory::read(pointer, length) else {
        return stop(request, "its body cannot be read");
    };
    if let Route::Upload(channel) = route
        && EXECUTOR.get().is_some()
    {
        let mut disguised = bytes.clone();
        if crate::drafts::disguise(channel, &mut disguised) {
            return match crate::requests::write_heap(pointer, &disguised) {
                Ok(()) => {
                    mark_checked(&disguised);
                    log("send", "INFO", "reserved an upload for a draft in a protected conversation under a random name");
                }
                Err(_) => stop(request, "its upload reservation cannot be renamed"),
            };
        }
    }
    if let Route::Message(channel, None) = route
        && let Ok(serde_json::Value::Object(body)) = serde_json::from_slice(&bytes)
    {
        if let Some(source) = forwarded(&body) {
            match forward(at, pointer, length, channel, source, &body) {
                Ok(size) => log(
                    "send",
                    "INFO",
                    &format!("sent a forward into a protected conversation as an encrypted copy ({size} bytes uploaded)"),
                ),
                Err(error) => {
                    blank(request, pointer, length);
                    return log("send", "WARN", &format!("refused a forward into a protected conversation: {error}"));
                }
            }
        } else if let Some(whole) = with_text_file(channel, &body) {
            if let Err(error) = put_body(at, pointer, length, &whole) {
                blank(request, pointer, length);
                return log("send", "WARN", &format!("refused a message with a long text to a protected conversation: {error}"));
            }
        } else if let Some(text) = unsealed_text(channel, &body) {
            match seal_text(at, pointer, length, channel, text, &body) {
                Ok((size, long)) => {
                    let how = if long { ", its text as a file" } else { "" };
                    log("send", "INFO", &format!("encrypted a message to a protected conversation ({size} bytes{how})"))
                }
                Err(error) => {
                    blank(request, pointer, length);
                    return log(
                        "send",
                        "WARN",
                        &format!("refused a plaintext message to a protected conversation: {error}"),
                    );
                }
            }
        }
    }
    if let Route::Message(channel, Some(message)) = route
        && let Ok(serde_json::Value::Object(body)) = serde_json::from_slice(&bytes)
        && let Some(whole) = with_edited_files(channel, message, &body)
        && let Err(error) = put_body(at, pointer, length, &whole)
    {
        blank(request, pointer, length);
        return log("send", "WARN", &format!("refused an edit in a protected conversation: {error}"));
    }
    settle(out, request, &route);
}

/// The text a new message's body would carry into the protected
/// conversation `channel` as it was typed: text without files that no gate
/// sealed for this send. An envelope typed by hand is such text too. A
/// message with files was sealed whole by the body gate, or is refused.
fn unsealed_text<'a>(channel: u64, body: &'a serde_json::Map<String, serde_json::Value>) -> Option<&'a str> {
    let text = body.get("content")?.as_str()?;
    let files = body.get("attachments").is_some_and(|files| files.as_array().is_none_or(|files| !files.is_empty()));
    (!text.is_empty() && !files && !awaits_sending(channel, text)).then_some(text)
}

/// `body` with `envelope` as its text and the encrypted `files`.
fn sealed_body(
    body: &serde_json::Map<String, serde_json::Value>,
    envelope: &str,
    files: &[(String, String)],
) -> String {
    let mut sealed = body.clone();
    sealed.insert("content".to_owned(), envelope.into());
    if !files.is_empty() {
        sealed.insert("attachments".to_owned(), uploads(files, 0).into());
    }
    serde_json::Value::Object(sealed).to_string()
}

/// Encrypted files (name, uploaded name) as a message's body lists them,
/// numbered from `first` on.
fn uploads(files: &[(String, String)], first: u64) -> Vec<serde_json::Value> {
    (first..)
        .zip(files)
        .map(|(id, (name, uploaded))| {
            serde_json::json!({ "id": id.to_string(), "filename": name, "uploaded_filename": uploaded })
        })
        .collect()
}

/// The body of an edit of message `message`, with the files it was sealed
/// with in place of those the message has. None for one that keeps them.
fn with_edited_files(
    channel: u64,
    message: u64,
    body: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let digest: [u8; 32] = Sha256::digest(body.get("content")?.as_str()?).into();
    let files = {
        let pending = AUTHORIZED.lock().unwrap_or_else(PoisonError::into_inner);
        let record = pending.iter().find(|record| {
            record.refiles && record.channel == channel && record.message == Some(message) && record.digest == digest
        })?;
        uploads(&record.files, 0)
    };
    let mut whole = body.clone();
    whole.insert("attachments".to_owned(), files.into());
    Some(serde_json::Value::Object(whole).to_string())
}

/// `body` with the encrypted file that holds its text. The body gate sealed
/// the message with its files, and Phoenix's message has an entry for each
/// of those only. None for any other message.
fn with_text_file(channel: u64, body: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let listed = body.get("attachments")?.as_array().filter(|listed| !listed.is_empty())?;
    let digest: [u8; 32] = Sha256::digest(body.get("content")?.as_str()?).into();
    let more = {
        let pending = AUTHORIZED.lock().unwrap_or_else(PoisonError::into_inner);
        let record = pending
            .iter()
            .find(|record| record.channel == channel && record.message.is_none() && record.digest == digest)?;
        record.files.get(listed.len()..).filter(|more| !more.is_empty())?.to_vec()
    };
    let id = |file: &serde_json::Value| file["id"].as_u64().or_else(|| file["id"].as_str()?.parse().ok());
    let last = listed.iter().filter_map(id).max().unwrap_or(0);
    let mut whole = body.clone();
    whole.get_mut("attachments")?.as_array_mut()?.extend(uploads(&more, last.checked_add(1)?));
    Some(serde_json::Value::Object(whole).to_string())
}

/// Turns the text of the new message serialized at `pointer` into the
/// encrypting plugin's envelope for the protected conversation `channel`.
/// Returns the envelope's size, and whether the text is in a file.
fn seal_text(
    at: usize,
    pointer: usize,
    length: usize,
    channel: u64,
    text: &str,
    body: &serde_json::Map<String, serde_json::Value>,
) -> Result<(usize, bool), String> {
    // One that is protected for another account signed in here is asked for
    // all the same: the plugin refuses it, and tells its sender why.
    let account = sender(channel).ok_or(SESSION_UNAVAILABLE)?;
    // What was made while the request waited, if the plugin that made it
    // still encrypts; it is made now otherwise.
    let current = PREPARER.read().unwrap_or_else(PoisonError::into_inner).as_ref().map(|preparer| preparer.generation);
    let ahead = crate::send_wait::sealed(account, channel, text).filter(|sending| current == Some(sending.generation));
    let Sending { generation, envelope, files, transfer } = match ahead {
        Some(sending) => sending,
        None => seal_message(account, channel, text)?,
    };
    if !looks_encrypted(&envelope) {
        return Err("Secure Messaging returned an invalid envelope".into());
    }
    if PREPARER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|preparer| preparer.generation != generation)
    {
        return Err("the encrypting plugin changed during the send".into());
    }
    put_body(at, pointer, length, &sealed_body(body, &envelope, &files))?;
    let long = !files.is_empty();
    authorize(channel, None, &envelope, files, transfer);
    Ok((envelope.len(), long))
}

/// Checks the serialized body as it now is against its route, and blanks
/// one that may not go.
fn settle(out: usize, request: usize, route: &Route) {
    let Some((_, pointer, length)) = serialized_body(out) else {
        return stop(request, "its body cannot be found");
    };
    let Some(bytes) = memory::read(pointer, length) else {
        return stop(request, "its body cannot be read");
    };
    match body_verdict(route, &bytes) {
        Ok(()) => {
            mark_checked(&bytes);
            log("send", "INFO", &format!("checked a {length}-byte request to a protected conversation"));
        }
        Err(reason) => {
            let fields = field_names(&bytes);
            blank(request, pointer, length);
            log(
                "send",
                "WARN",
                &format!("blanked a {length}-byte request to a protected conversation: {reason} (fields: {fields})"),
            );
        }
    }
}

/// A serialized body whose request has no readable route: as
/// [`guard_unrouted`], where the body is always found.
fn guard_unrouted_serialized(out: usize, request: usize) {
    if !policy::any_protected() {
        return;
    }
    let Some((_, pointer, length)) = serialized_body(out) else { return };
    if memory::read(pointer, length).is_none_or(|bytes| unrouted_plain(&bytes)) {
        blank(request, pointer, length);
        log(
            "send",
            "ERROR",
            &format!("blanked a {length}-byte message request whose route could not be read"),
        );
    }
}

// ---------------------------------------------------------------------------
// Forwards into protected conversations.

/// What an encrypted copy keeps of the body of the forward it replaces:
/// what Phoenix matches Discord's answer to its pending message by.
const FORWARD_KEPT: [&str; 4] = ["nonce", "enforce_nonce", "tts", "mobile_network_type"];

/// The conversation and message a body forwards, if it is a forward.
fn forwarded(body: &serde_json::Map<String, serde_json::Value>) -> Option<(u64, u64)> {
    let reference = body.get("message_reference")?;
    if reference.get("type").and_then(serde_json::Value::as_u64) != Some(1) {
        return None;
    }
    let id = |key: &str| {
        let value = reference.get(key)?;
        value.as_u64().or_else(|| value.as_str()?.parse().ok())
    };
    Some((id("channel_id")?, id("message_id")?))
}

/// The body of the message sent in place of the forward `body`: `envelope`
/// with the encrypted files uploaded as `files` (name, uploaded name).
fn forward_body(
    body: &serde_json::Map<String, serde_json::Value>,
    envelope: &str,
    files: &[(String, String)],
) -> String {
    let mut copy = serde_json::Map::new();
    for key in FORWARD_KEPT {
        if let Some(value) = body.get(key) {
            copy.insert(key.to_owned(), value.clone());
        }
    }
    copy.insert("content".to_owned(), envelope.into());
    if !files.is_empty() {
        copy.insert("attachments".to_owned(), uploads(files, 0).into());
    }
    serde_json::Value::Object(copy).to_string()
}

/// The message a forward names, as Discord has it now.
fn forwarded_message(channel: u64, message: u64) -> Result<String, String> {
    let page = crate::session::json("GET", &format!("/channels/{channel}/messages?limit=1&around={message}"), None)?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&page).map_err(|_| "Discord's copy of the forwarded message is unreadable")?;
    let id = message.to_string();
    rows.into_iter()
        .find(|row| row["id"].as_str() == Some(id.as_str()))
        .map(|row| row.to_string())
        .ok_or_else(|| "the forwarded message is gone".to_owned())
}

/// Turns the forward serialized at `pointer` into a message of the
/// protected conversation `channel`: the encrypting plugin's sealed copy of
/// the forwarded message, its encrypted files uploaded. Returns the size of
/// those files.
fn forward(
    at: usize,
    pointer: usize,
    length: usize,
    channel: u64,
    (from, message): (u64, u64),
    body: &serde_json::Map<String, serde_json::Value>,
) -> Result<usize, String> {
    let account = sender(channel).ok_or(SESSION_UNAVAILABLE)?;
    let source = forwarded_message(from, message)?;
    let (generation, sealed) = {
        let slot = FORWARDER.read().unwrap_or_else(PoisonError::into_inner);
        let (generation, forward) = slot.as_ref().ok_or("no plugin forwards into protected conversations")?;
        (*generation, forward(account, channel, &source).ok_or("Secure Messaging refused the forward")?)
    };
    drop(source);
    if !looks_encrypted(&sealed.envelope) || sealed.files.len() > protonncord_pcem::attachment::MAX_FILES {
        return Err("Secure Messaging returned an invalid sealed message".into());
    }
    let names: Vec<String> = sealed.files.iter().map(|(name, _)| name.clone()).collect();
    let size = sealed.files.iter().map(|(_, bytes)| bytes.len()).sum();
    let uploaded =
        if sealed.files.is_empty() { Vec::new() } else { crate::drafts::upload(Some(account), channel, &sealed.files)? };
    if FORWARDER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_none_or(|(owner, _)| *owner != generation)
    {
        return Err("the encrypting plugin changed during the forward".into());
    }
    let files: Vec<(String, String)> = names.into_iter().zip(uploaded).collect();
    put_body(at, pointer, length, &forward_body(body, &sealed.envelope, &files))?;
    authorize(channel, None, &sealed.envelope, files, None);
    Ok(size)
}

// ---------------------------------------------------------------------------
// Send hooks: plugins changing what the user sends or edits.

/// A plugin's send hook: account, channel, edited message (0 for a new
/// one), the JSON body. Returns the body to send instead, if any.
pub(crate) type SendHook = Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;

static SEND_HOOKS: RwLock<Vec<(u64, SendHook)>> = RwLock::new(Vec::new());
static SEND_HOOKS_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The plugin generations whose hooks are called ahead of a new message.
static SEND_AHEAD: RwLock<Vec<u64>> = RwLock::new(Vec::new());
static SEND_AHEAD_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The plugin generations whose changes have been logged once.
static SEND_HOOKS_LOGGED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
const MAX_SEND_BODY: usize = protoncord_phoenix_api::MAX_SEND_BODY;

/// Sets, or with `None` removes, one plugin generation's send hook. Hooks
/// run in the order they were first set.
pub(crate) fn set_send_hook(owner: u64, hook: Option<SendHook>) {
    let mut hooks = SEND_HOOKS.write().unwrap_or_else(PoisonError::into_inner);
    match (hooks.iter().position(|(id, _)| *id == owner), hook) {
        (Some(at), Some(hook)) => hooks[at].1 = hook,
        (None, Some(hook)) => hooks.push((owner, hook)),
        (Some(at), None) => drop(hooks.remove(at)),
        (None, None) => {}
    }
    SEND_HOOKS_ANY.store(!hooks.is_empty(), Ordering::Release);
    let hooked = hooks.iter().any(|(id, _)| *id == owner);
    drop(hooks);
    if !hooked {
        set_send_ahead(owner, false);
    }
}

/// Whether one plugin generation's send hook is called ahead of each new
/// message too ([`ask_ahead`]).
pub(crate) fn set_send_ahead(owner: u64, ahead: bool) {
    let mut owners = SEND_AHEAD.write().unwrap_or_else(PoisonError::into_inner);
    owners.retain(|id| *id != owner);
    if ahead {
        owners.push(owner);
    }
    SEND_AHEAD_ANY.store(!owners.is_empty(), Ordering::Release);
}

/// Whether any hook is called ahead.
pub(crate) fn any_ahead() -> bool {
    SEND_AHEAD_ANY.load(Ordering::Acquire) && SEND_HOOKS_ANY.load(Ordering::Acquire)
}

/// Calls the hooks that asked for it with the text of a new message that
/// is about to be sent in `channel`, in a body of its own. What they answer
/// is dropped: they are asked again with the message's real body, and
/// answer then from what they worked out now. Not for a protected
/// conversation, whose text no hook is given.
pub(crate) fn ask_ahead(account: u64, channel: u64, text: &str) {
    if policy::is_protected(account, channel) || policy::channel_protected(channel) {
        return;
    }
    let body = serde_json::json!({ "content": text }).to_string();
    let owners = SEND_AHEAD.read().unwrap_or_else(PoisonError::into_inner).clone();
    for (owner, hook) in SEND_HOOKS.read().unwrap_or_else(PoisonError::into_inner).iter() {
        if owners.contains(owner) {
            let _ = hook(account, channel, 0, &body);
        }
    }
}

/// The serialized body Phoenix built for a request: the JSON message
/// object's pointer and length, and where in `out` they are.
pub(crate) fn serialized_body(out: usize) -> Option<(usize, usize, usize)> {
    let words = memory::read(out, 9 * 8)?;
    let word = |i: usize| usize::from_le_bytes(words[i * 8..i * 8 + 8].try_into().unwrap());
    (0..8).find_map(|i| {
        let (pointer, length) = (word(i), word(i + 1));
        (pointer >= 0x10000
            && pointer >> 47 == 0
            && (2..=LONGEST_TEXT).contains(&length)
            && memory::read(pointer, 1).is_some_and(|first| first[0] == b'{')
            && memory::read(pointer, length).is_some_and(|body| is_message_json(&body)))
        .then_some((out + i * 8, pointer, length))
    })
}

/// Runs the plugins' send hooks on a message being created or edited,
/// outside protected conversations, and puts what they answer in the body
/// Phoenix sends.
fn run_send_hooks(out: usize, request: usize) {
    if !SEND_HOOKS_ANY.load(Ordering::Acquire) {
        return;
    }
    let Some(Route::Message(channel, message)) = request_paths(request).iter().find_map(|path| route(path)) else {
        return;
    };
    let Some((at, pointer, length)) = serialized_body(out).filter(|&(_, _, length)| length <= MAX_SEND_BODY) else {
        return;
    };
    let account = sender(channel).unwrap_or(0);
    if policy::is_protected(account, channel) || policy::channel_protected(channel) {
        return;
    }
    let Some(original) = memory::read(pointer, length).and_then(|bytes| String::from_utf8(bytes).ok()) else { return };
    let mut body = original.clone();
    let mut changed_by = Vec::new();
    let started = Instant::now();
    for (owner, hook) in SEND_HOOKS.read().unwrap_or_else(PoisonError::into_inner).iter() {
        if let Some(answer) = hook(account, channel, message.unwrap_or(0), &body)
            && let Some(answer) = keep_nonce(&original, &answer)
        {
            body = answer;
            changed_by.push(*owner);
        }
    }
    note_slow_hooks(started.elapsed());
    if body == original {
        return;
    }
    match put_body(at, pointer, length, &body) {
        Ok(()) => {
            let mut logged = SEND_HOOKS_LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
            for owner in changed_by {
                if !logged.contains(&owner) {
                    logged.push(owner);
                    log("send", "INFO", "a plugin changed a message before it was sent; later changes are not logged");
                }
            }
        }
        Err(why) => log("send", "WARN", &format!("cannot change a message as a plugin asked: {why}")),
    }
}

/// Logs, a few times, that the plugins' send hooks kept a message waiting,
/// and whether the window waited with it: a hook that asks the network
/// holds whichever of Phoenix's threads builds the request.
fn note_slow_hooks(took: Duration) {
    use std::sync::atomic::AtomicU32;
    use windows_sys::Win32::{System::Threading::GetCurrentThreadId, UI::WindowsAndMessaging::GetWindowThreadProcessId};
    static NOTED: AtomicU32 = AtomicU32::new(0);
    if took < Duration::from_millis(100) || NOTED.fetch_add(1, Ordering::Relaxed) >= 8 {
        return;
    }
    let window = crate::window::handle();
    // SAFETY: a query about a window handle.
    let frozen = !window.is_null() && unsafe { GetWindowThreadProcessId(window, std::ptr::null_mut()) == GetCurrentThreadId() };
    log(
        "send",
        if frozen { "WARN" } else { "INFO" },
        &format!(
            "plugins kept a message for {} ms before it was sent, {}",
            took.as_millis(),
            if frozen { "and the window with it" } else { "off the window's thread" }
        ),
    );
}

/// A hook's answer, if it is a JSON object of a size that can be sent, with
/// the `nonce` and `enforce_nonce` of the original: Phoenix matches its
/// pending message to Discord's answer by them.
fn keep_nonce(original: &str, answer: &str) -> Option<String> {
    use serde_json::Value;
    let Ok(Value::Object(original)) = serde_json::from_str::<Value>(original) else { return None };
    let Ok(Value::Object(mut answer)) = serde_json::from_str::<Value>(answer) else { return None };
    for key in ["nonce", "enforce_nonce"] {
        match original.get(key) {
            Some(value) => answer.insert(key.to_owned(), value.clone()),
            None => answer.remove(key),
        };
    }
    let answer = serde_json::to_string(&Value::Object(answer)).ok()?;
    (answer.len() <= MAX_SEND_BODY).then_some(answer)
}

/// The most spaces a new body is padded with. A long text in a file leaves
/// a body of a few hundred bytes where megabytes were, and those would all
/// be sent.
const MOST_PADDING: usize = 4096;

/// Puts `body` where Phoenix's serialized body is: the `Bytes` whose
/// pointer and length are at `at`, with its data word after them. A body a
/// little shorter than the old one is written over it, padded with spaces;
/// any other goes in a new buffer.
fn put_body(at: usize, pointer: usize, length: usize, body: &str) -> Result<(), String> {
    let spare = length.checked_sub(body.len());
    if spare.is_none_or(|spare| spare > MOST_PADDING) {
        let moved = move_body(at, pointer, length, body);
        if moved.is_ok() || spare.is_none() {
            return moved;
        }
    }
    let mut bytes = body.as_bytes().to_vec();
    bytes.resize(length, b' ');
    crate::requests::write_heap(pointer, &bytes)
}

/// Puts `body` in a new buffer from Phoenix's allocator, for `put_body`.
/// Nothing is changed when it fails.
fn move_body(at: usize, pointer: usize, length: usize, body: &str) -> Result<(), String> {
    let data = memory::read_usize(at + 16).ok_or("its body cannot be read")?;
    let buffer = settings::phoenix_alloc(body.len()).ok_or("Phoenix's allocator is not found")? as usize;
    // SAFETY: the new buffer holds `body.len()` bytes; the old one is
    // writable for its length.
    unsafe {
        std::ptr::copy_nonoverlapping(body.as_ptr(), buffer as *mut u8, body.len());
        if data & 1 == 1 {
            // A `Bytes` made from a whole `Vec`: its data word is the buffer
            // it frees, tagged, and its length the buffer's size, so the new
            // buffer takes over and is freed in its place. The old one is
            // erased and left.
            if data != pointer | 1 {
                return Err("its body is a part of a larger buffer".into());
            }
            *((at + 16) as *mut usize) = buffer | 1;
        }
        // Otherwise the data word owns the old buffer, which it still
        // frees; the new one is left when the request ends.
        std::ptr::write_bytes(pointer as *mut u8, b' ', length);
        *(at as *mut usize) = buffer;
        *((at + 8) as *mut usize) = body.len();
    }
    Ok(())
}

/// The `String` of field `key` of the JSON object at `value`, if it is a
/// string. Anything that does not look like an object has none.
fn object_string(value: usize, key: &str) -> Option<usize> {
    let bytes = memory::read(value, 24)?;
    let word = |i: usize| usize::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
    let (capacity, entries, count) = (word(0), word(1), word(2));
    // Every other kind of value has the top bit of its first word set.
    if capacity >> 63 != 0 || count > capacity || count > MAX_FIELDS {
        return None;
    }
    (0..count)
        .map(|index| entries + index * ENTRY)
        .find(|&entry| text_at(entry).as_deref() == Some(key))
        .filter(|&entry| memory::read_usize(entry + ENTRY_VALUE) == Some(VALUE_STRING))
        .map(|entry| entry + ENTRY_VALUE + 8)
}

fn edit(account: u64, channel: u64, message: u64, text: &str) -> Option<(u64, String)> {
    let slot = EDITOR.read().unwrap_or_else(PoisonError::into_inner);
    let (generation, editor) = slot.as_ref()?;
    let mut output = String::new();
    let mut sink = |part: &str| output.push_str(part);
    (editor.seal)(account, channel, message, text, &mut sink).then_some((*generation, output))
}

/// The new text of message `message`, sealed, and whether the message's
/// files become those it was sealed with. An edit the editor refuses is
/// given to the edit sealer: a text too long for an envelope goes as a file.
pub(crate) fn seal_edit(account: u64, channel: u64, message: u64, text: &str) -> Result<(Sending, bool), String> {
    if let Some((generation, envelope)) = edit(account, channel, message, text) {
        return Ok((Sending { generation, envelope, files: Vec::new(), transfer: None }, false));
    }
    let (generation, sealed) = {
        let slot = EDIT_SEALER.read().unwrap_or_else(PoisonError::into_inner);
        let (generation, seal) = slot.as_ref().ok_or("no plugin seals it")?;
        (*generation, seal(account, channel, message, text).ok_or("Secure Messaging refused it")?)
    };
    if sealed.files.len() > protonncord_pcem::attachment::MAX_FILES {
        return Err("Secure Messaging returned too many files".into());
    }
    Ok((start_upload(generation, account, channel, sealed)?, true))
}

/// The text the editor of the account's own message starts with, given the
/// envelope the message holds: what the encrypting plugin opens it to. Runs
/// on Phoenix's UI thread, so it never waits for a plugin being replaced.
pub(crate) fn editable(account: u64, channel: u64, message: u64, envelope: &str) -> Option<String> {
    let slot = match EDITOR.try_read() {
        Ok(slot) => slot,
        Err(std::sync::TryLockError::WouldBlock) => return None,
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
    };
    let open = slot.as_ref()?.1.open.as_ref()?;
    let mut output = String::new();
    let mut sink = |part: &str| output.push_str(part);
    open(account, channel, message, envelope, &mut sink).then_some(output)
}

/// An edit of a message in a protected conversation, before its body is
/// serialized: its new text becomes a new envelope for that message, or is
/// emptied, and the transport gate then refuses the edit.
fn guard_edit(value: usize, request: usize) {
    if value == 0 {
        return;
    }
    let Ok(Some(Route::Message(channel, Some(message)))) = protected_route(request) else {
        return;
    };
    // A body without text (an embed suppressed) has nothing to encrypt; one
    // laid out otherwise is left to the transport gate.
    let Some(content) = object_string(value, "content") else {
        return;
    };
    let Some(text) = text_at(content) else {
        clear(content);
        return log("send", "ERROR", "refused an edit whose text could not be read");
    };
    // An envelope typed by hand was sealed for no edit: the transport gate
    // refuses it.
    if text.is_empty() || looks_encrypted(&text) {
        return;
    }
    // What was made while the request waited, if the plugin that made it
    // still encrypts; it is made now otherwise.
    let current = EDITOR.read().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(generation, _)| *generation);
    let sealed = sender(channel)
        .ok_or_else(|| SESSION_UNAVAILABLE.to_owned())
        .and_then(|account| {
            crate::send_wait::sealed_edit(account, channel, message, &text)
                .filter(|(sending, _)| current == Some(sending.generation))
                .map_or_else(|| seal_edit(account, channel, message, &text), Ok)
        })
        .and_then(|(sending, refiles)| {
            let written = looks_encrypted(&sending.envelope) && replace(content, &sending.envelope);
            if written { Ok((sending, refiles)) } else { Err("its envelope cannot be written".into()) }
        });
    let (Sending { generation, envelope, files, transfer }, refiles) = match sealed {
        Ok(sealed) => sealed,
        Err(error) => {
            clear(content);
            return log("send", "WARN", &format!("refused a plaintext edit in a protected conversation: {error}"));
        }
    };
    let current = EDITOR.read().unwrap_or_else(PoisonError::into_inner);
    if current.as_ref().is_none_or(|(owner, _)| *owner != generation) {
        return log("send", "WARN", "the encrypting plugin changed during an edit");
    }
    let how = if files.is_empty() { "" } else { ", its text as a file" };
    log("send", "INFO", &format!("encrypted an edit in a protected conversation ({} bytes{how})", envelope.len()));
    let digest = Sha256::digest(&envelope).into();
    note_authorized(Authorized {
        channel,
        message: Some(message),
        digest,
        files,
        refiles,
        transfer,
        made: Instant::now(),
    });
}

unsafe extern "C" fn response_gate(out: usize, future: usize, context: usize, d: usize) -> usize {
    // A new message its plugins are still working on is not polled yet:
    // the request is pending, as one Discord has not answered.
    if std::panic::catch_unwind(|| crate::send_wait::before_poll(out, future, context)).unwrap_or(false) {
        return out;
    }
    let original = EXECUTOR.get().expect("installed before use");
    let previous = POLLING.try_with(|polling| polling.replace(future)).unwrap_or(0);
    // SAFETY: forwards the original arguments.
    let result = unsafe { original(out, future, context, d) };
    let _ = POLLING.try_with(|polling| polling.set(previous));
    let _ = std::panic::catch_unwind(|| {
        crate::send_wait::after_poll(out, future);
        if crate::drafts::awaiting() {
            redirect_answer(out);
        }
    });
    result
}

/// Finds Discord's answer to an upload reservation a few pointers deep from
/// the executor's output and points its upload URLs at the loopback server.
fn redirect_answer(out: usize) {
    json_near(out, |pointer, length| {
        let Some(mut answer) = memory::read(pointer, length) else { return false };
        if memchr::memmem::find(&answer, b"\"upload_url\"").is_none() {
            return false;
        }
        let Some(redirected) = crate::drafts::redirect(&mut answer) else { return false };
        match crate::requests::write_heap(pointer, &answer) {
            Ok(()) => {
                if redirected.protected > 0 {
                    log("send", "INFO", "a draft's upload in a protected conversation stays on this computer");
                }
                if redirected.held > 0 {
                    log("send", "INFO", "a draft's upload waits on this computer for the upload hooks");
                }
            }
            Err(_) if redirected.protected > 0 => log(
                "send",
                "ERROR",
                "Discord's answer to a protected draft's upload reservation cannot be changed; that file may be uploaded unencrypted",
            ),
            Err(_) => log(
                "send",
                "WARN",
                "Discord's answer to an upload reservation cannot be changed; its files are uploaded as they are",
            ),
        }
        true
    });
}

/// Calls `visit` with the pointer and length of each buffer that starts as
/// a JSON object within `BODY_DEPTH` pointers of `root`, until it takes
/// one. Nearest first: walked depth first, the blocks under the first
/// pointers met use up everything that may be read, and a buffer one
/// pointer away is missed whenever it is not among them.
fn json_near(root: usize, mut visit: impl FnMut(usize, usize) -> bool) -> bool {
    let mut seen = HashSet::new();
    let mut level = vec![root];
    for depth in 0..=BODY_DEPTH {
        let mut next = Vec::new();
        for address in level {
            if seen.len() >= BODY_BLOCKS {
                return false;
            }
            if !seen.insert(address) {
                continue;
            }
            let Some(bytes) = memory::read(address, BODY_WINDOW) else { continue };
            let word = |i: usize| usize::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
            for offset in (0..BODY_WINDOW - 16).step_by(8) {
                let (pointer, length) = (word(offset), word(offset + 8));
                if pointer < 0x10000 || pointer >> 47 != 0 {
                    continue;
                }
                if (2..=1 << 20).contains(&length)
                    && memory::read(pointer, 1).is_some_and(|first| first[0] == b'{')
                    && visit(pointer, length)
                {
                    return true;
                }
                if depth < BODY_DEPTH {
                    next.push(pointer);
                }
            }
        }
        level = next;
    }
    false
}

/// The request's JSON body, found by content a few pointers deep from the
/// builder's output: a buffer that parses as a JSON object carrying message
/// or upload fields. Only such a buffer is ever written to.
pub(crate) fn find_json_body(out: usize) -> Option<(usize, usize)> {
    let mut found = None;
    json_near(out, |pointer, length| {
        if memory::read(pointer, length).is_some_and(|body| is_message_json(&body)) {
            found = Some((pointer, length));
        }
        found.is_some()
    });
    found
}

/// The fields a message or upload request can carry: every field of
/// `ProtectedBody`. A body with any of them is checked, so that one without
/// text (a poll, a forward, embeds alone) is not taken for no body at all.
const MESSAGE_FIELDS: [&str; 17] = [
    "content",
    "nonce",
    "message_reference",
    "allowed_mentions",
    "tts",
    "enforce_nonce",
    "flags",
    "mobile_network_type",
    "activity",
    "application_id",
    "poll",
    "attachments",
    "files",
    "sticker_ids",
    "components",
    "embeds",
    "message_snapshots",
];

/// Whether `body` is a JSON object with the fields of a message or upload
/// request.
fn is_message_json(body: &[u8]) -> bool {
    matches!(
        serde_json::from_slice::<serde_json::Value>(body),
        Ok(serde_json::Value::Object(fields))
            if MESSAGE_FIELDS.iter().any(|key| fields.contains_key(*key))
    )
}

// ---------------------------------------------------------------------------
// Out-of-band operations use the session `crate::session` recognises in
// Phoenix's REST client; until Phoenix has made a request there is none.
pub(crate) const SESSION_UNAVAILABLE: &str =
    "Waiting for Discord sign-in";

pub(crate) fn account() -> Option<u64> {
    crate::session::account()
}

/// The account a message to `channel` being made on this thread is sent
/// as (see `sender_in`).
pub(crate) fn sender(channel: u64) -> Option<u64> {
    sender_in(polling_future(), channel)
}

/// The account the request of the executor future `future` (0 for none) is
/// sent as. Phoenix keeps every signed-in account connected, so it is the
/// one whose REST client the future holds, else the one that reaches the
/// channel, not just the one its window shows.
pub(crate) fn sender_in(future: usize, channel: u64) -> Option<u64> {
    crate::session::account_in(future).or_else(|| crate::session::account_for(channel))
}

/// Downloads an attachment from Discord's CDN for `(channel, attachment_id)`.
pub(crate) fn download_attachment(
    channel: u64,
    attachment_id: u64,
    url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if max_bytes == 0 || max_bytes > MAX_ATTACHMENT_BYTES {
        return Err("attachment download limit is out of bounds".into());
    }
    crate::net::download_cdn(url, channel, attachment_id, max_bytes)
}


#[cfg(test)]
mod tests {
    use super::*;

    fn announcement() -> String {
        let identity = protonncord_pcem::Identity::generate(protonncord_pcem::now()).unwrap();
        protonncord_pcem::announce(&identity, "100000000000000001").unwrap()
    }

    #[test]
    fn only_encoded_envelopes_look_encrypted() {
        assert!(looks_encrypted(&announcement()));
        assert!(!looks_encrypted("PCEM3:hello"));
        assert!(!looks_encrypted("PCEK1:{}"));
        assert!(!looks_encrypted("hello"));
        assert!(!looks_encrypted(&format!("PCEM3:{}", "x".repeat(2000))));
    }

    #[test]
    fn reaction_clicks_are_neither_message_edits_nor_uploads() {
        for emoji in ["👍", "%F0%9F%91%8D", "party:123", "party%3A123"] {
            for suffix in ["@me", "%40me", "@me?type=0", "@me?type=1"] {
                assert_eq!(route(&format!("/channels/12/messages/34/reactions/{emoji}/{suffix}")), None);
            }
        }
    }

    #[test]
    fn routes_name_the_conversation_content_goes_into() {
        assert_eq!(route("/channels/12/messages"), Some(Route::Message(12, None)));
        assert_eq!(route("/channels/12/messages/34"), Some(Route::Message(12, Some(34))));
        assert_eq!(route("channels/12/messages/34"), Some(Route::Message(12, Some(34))));
        assert_eq!(route("/channels/12/messages/x"), None);
        assert_eq!(
            route("/channels/12/messages?around=5"),
            Some(Route::Message(12, None))
        );
        assert_eq!(route("/channels/12/attachments"), Some(Route::Upload(12)));
        assert_eq!(route("/channels/12/messages/34/ack"), None);
        assert_eq!(route("/channels/12/typing"), None);
        assert_eq!(route("/users/@me"), None);
    }

    #[test]
    fn only_our_own_reaction_operations_signal_a_redraw() {
        for path in [
            "/channels/12/messages/34/reactions/✅/@me",
            "/channels/12/messages/34/reactions/%F0%9F%98%AD/%40me?type=0",
            "/channels/12/messages/34/reactions/party%3A123/@me?type=1",
            "/channels/12/messages/34/reactions/party:123/@me",
            // Removals, as Phoenix sends them: the burst flag before the user.
            "/channels/12/messages/34/reactions/%E2%9C%85/0/%40me?burst=false",
            "/channels/12/messages/34/reactions/party%3A123/1/@me?burst=true",
        ] {
            assert_eq!(reaction_target(path), Some((12, 34)), "{path}");
            assert_eq!(route(path), None);
        }
        for path in [
            "/channels/12/messages/34", "/channels/12/messages/34/ack",
            "/channels/12/messages/34/reactions",
            "/channels/12/messages/34/reactions/✅?limit=25",
            "/channels/12/messages/34/reactions/✅/56",
            "/channels/12/messages/34/reactions/✅/0/56",
            "/channels/12/messages/34/reactions/✅/@me/extra",
            "/channels/12/messages/34/reactions/✅/x/@me",
            "/channels/12/messages/34/reactions/✅//@me",
            "/channels/12/messages/34/reactions/✅/0/@me/extra",
            "/channels/12/messages/34/reactions//@me",
            "/channels/0/messages/34/reactions/✅/@me",
            "/channels/12/messages/0/reactions/✅/@me",
        ] {
            assert_eq!(reaction_target(path), None, "{path}");
        }
    }

    #[test]
    fn only_ciphertext_bodies_pass() {
        let message = Route::Message(1, None);
        let envelope = announcement();
        let encrypted =
            serde_json::json!({"content": &envelope, "nonce": "1", "tts": false}).to_string();
        assert!(!body_allowed(&message, encrypted.as_bytes()));
        authorize(1, None, &envelope, Vec::new(), None);
        assert!(!body_allowed(&Route::Message(2, None), encrypted.as_bytes()));
        // An envelope sealed for a new message cannot replace an old one.
        assert!(!body_allowed(&Route::Message(1, Some(7)), encrypted.as_bytes()));
        assert!(body_allowed(&message, encrypted.as_bytes()));
        assert!(!body_allowed(&message, encrypted.as_bytes()));
        assert!(body_allowed(&message, b""));
        assert!(body_allowed(
            &message,
            br#"{"content":"","message_reference":{"message_id":"1"}}"#
        ));
        assert!(!body_allowed(
            &message,
            br#"{"content":"","message_reference":{"message_id":"1","type":1}}"#
        ));
        assert!(!body_allowed(&message, br#"{"content":"hello"}"#));
        // Phoenix's own send body, as captured from a protected send.
        let phoenix = serde_json::json!({
            "content": &envelope, "enforce_nonce": true, "flags": 0,
            "mobile_network_type": "unknown", "nonce": "1445678901234567890", "tts": false,
        })
        .to_string();
        authorize(1, None, &envelope, Vec::new(), None);
        assert!(body_allowed(&message, phoenix.as_bytes()));
        assert!(!body_allowed(
            &message,
            br#"{"content":"","mobile_network_type":"Secret Text"}"#
        ));
        for body in [
            r#"{"content":"secret","content":""}"#,
            r#"{"content":"","new_message_field":"secret"}"#,
            r#"{"content":"","nonce":"secret"}"#,
            r#"{"content":"","allowed_mentions":{"users":["secret"]}}"#,
            r#"{"content":"","message_reference":{"message_id":"1","caption":"secret"}}"#,
            r#"{"content":"","embeds":[{"title":"secret"}]}"#,
        ] {
            assert!(!body_allowed(&message, body.as_bytes()));
        }
        assert!(!body_allowed(
            &message,
            br#"{"content":"","attachments":[{"id":"0"}]}"#
        ));
        assert!(!body_allowed(
            &message,
            br#"{"content":"","sticker_ids":["1"]}"#
        ));
        assert!(!body_allowed(
            &message,
            br#"{"content":"","files":[{"id":"0"}]}"#
        ));
        assert!(!body_allowed(&message, b"--boundary\r\n"));
        assert!(!body_allowed(&Route::Upload(1), br#"{"files":[]}"#));
    }

    #[test]
    fn only_authorized_encrypted_attachments_pass() {
        let message = Route::Message(3, None);
        let envelope = announcement();
        let body = |filename: &str, uploaded: &str| {
            serde_json::json!({
                "content": &envelope, "nonce": "1",
                "attachments": [{"id": "0", "filename": filename, "uploaded_filename": uploaded}],
            })
            .to_string()
        };
        let file = ("pc-AAAAAAAAAAAAAAAAAAAAAA-0.pcaf".to_owned(), "slot/pc".to_owned());
        assert!(!body_allowed(&message, body(&file.0, &file.1).as_bytes()));
        authorize(3, None, &envelope, vec![file.clone()], None);
        assert!(!body_allowed(&message, body("photo.png", &file.1).as_bytes()));
        authorize(3, None, &envelope, vec![file.clone()], None);
        assert!(body_allowed(&message, body(&file.0, &file.1).as_bytes()));
        authorize(3, None, &envelope, vec![file.clone()], None);
        // Attachments never pass without the encrypted text they were sealed with.
        let bare = serde_json::json!({
            "content": "", "attachments": [{"id": "0", "filename": &file.0, "uploaded_filename": &file.1}],
        })
        .to_string();
        assert!(!body_allowed(&message, bare.as_bytes()));
        let described = serde_json::json!({
            "content": &envelope,
            "attachments": [{"id": "0", "filename": &file.0, "uploaded_filename": &file.1, "description": "secret"}],
        })
        .to_string();
        assert!(!body_allowed(&message, described.as_bytes()));
        // A new message cannot adopt a file by its id alone.
        let adopted = serde_json::json!({"content": &envelope, "attachments": [{"id": "5"}]}).to_string();
        assert!(!body_allowed(&message, adopted.as_bytes()));
    }

    #[test]
    fn a_message_leaves_once_its_files_are_uploaded_and_not_without_them() {
        use crate::drafts::Slot;
        fn put(url: &str, _: &[u8], going: &(dyn Fn() -> bool + Sync)) -> Result<u32, String> {
            let started = Instant::now();
            while going() && started.elapsed() < Duration::from_millis(150) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(if url == "fails" { 403 } else { 200 })
        }
        let message = Route::Message(31, None);
        let file = ("pc-AAAAAAAAAAAAAAAAAAAAAA-0.pcaf".to_owned(), "slot/pc".to_owned());
        for (url, leaves) in [("arrives", true), ("fails", false)] {
            let envelope = announcement();
            let body = serde_json::json!({
                "content": &envelope, "nonce": "1",
                "attachments": [{"id": "0", "filename": &file.0, "uploaded_filename": &file.1}],
            })
            .to_string();
            let transfer = Transfer::start_with(vec![Slot::at(&file.1, url)], vec![(file.0.clone(), vec![1])], put);
            authorize(31, None, &envelope, vec![file.clone()], Some(Arc::clone(&transfer)));
            assert!(uploading(&envelope).is_some_and(|waited| Arc::ptr_eq(&waited, &transfer)));
            assert!(uploading(&announcement()).is_none());
            assert!(transfer.ended().is_none(), "it is asked before the upload is done");
            assert_eq!(body_allowed(&message, body.as_bytes()), leaves);
            assert_eq!(transfer.ended().map(|(sent, _)| sent), Some(leaves));
            assert!(uploading(&envelope).is_none());
            assert!(!body_allowed(&message, body.as_bytes()), "used once");
        }
    }

    #[test]
    fn what_was_sealed_is_good_for_a_while_after_its_upload() {
        fn put(_: &str, _: &[u8], going: &(dyn Fn() -> bool + Sync)) -> Result<u32, String> {
            while going() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err("not wanted".into())
        }
        let record = |transfer| Authorized {
            channel: 1,
            message: None,
            digest: [0; 32],
            files: Vec::new(),
            refiles: false,
            transfer,
            made: Instant::now(),
        };
        let plain = record(None);
        assert!(plain.valid(plain.made) && !plain.valid(plain.made + AUTHORIZED_FOR));
        let slots = vec![crate::drafts::Slot::at("slot", "url")];
        let transfer = Transfer::start_with(slots, vec![("pc".into(), vec![1])], put);
        let mut slow = record(Some(Arc::clone(&transfer)));
        slow.made = Instant::now();
        assert!(slow.valid(slow.made + AUTHORIZED_FOR * 9), "its upload is not done");
        std::thread::sleep(Duration::from_millis(20));
        transfer.abandon();
        let _ = transfer.wait();
        let (_, ended) = transfer.ended().unwrap();
        assert!(slow.valid(slow.made + AUTHORIZED_FOR), "counted from when it was");
        assert!(!slow.valid(ended + AUTHORIZED_FOR));
    }

    #[test]
    fn a_text_too_long_for_its_envelope_goes_as_an_encrypted_file() {
        let destination = Route::Message(41, None);
        let pair = |name: &str| (format!("pc-AAAAAAAAAAAAAAAAAAAAAA-{name}.pcaf"), format!("slot/{name}"));
        let (first, own) = (pair("0"), pair("1"));
        // Text alone: the file is all the message has.
        for typed in [
            serde_json::json!({"content": "a long text", "nonce": "1", "tts": false, "flags": 0}),
            serde_json::json!({"content": "a long text", "nonce": "1", "attachments": []}),
        ] {
            let typed = typed.as_object().unwrap();
            assert_eq!(unsealed_text(41, typed), Some("a long text"));
            let envelope = announcement();
            let body = sealed_body(typed, &envelope, std::slice::from_ref(&own));
            assert!(!body_allowed(&destination, body.as_bytes()));
            authorize(41, None, &envelope, vec![own.clone()], None);
            // Never without its file, which would lose the text.
            let bare = sealed_body(typed, &envelope, &[]);
            assert!(!body_allowed(&destination, bare.as_bytes()));
            let sent: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(sent["nonce"], "1");
            assert_eq!(
                sent["attachments"],
                serde_json::json!([{"id": "0", "filename": &own.0, "uploaded_filename": &own.1}])
            );
            assert!(with_text_file(41, sent.as_object().unwrap()).is_none(), "it names all its files");
            assert!(body_allowed(&destination, body.as_bytes()));
        }
        // Beside files: Phoenix's message has an entry for each of those.
        let envelope = announcement();
        let listed = serde_json::json!({
            "content": &envelope, "nonce": "1",
            "attachments": [{"id": 7, "filename": &first.0, "uploaded_filename": &first.1, "is_clip": false}],
        });
        assert!(with_text_file(41, listed.as_object().unwrap()).is_none(), "nothing sealed it");
        authorize(41, None, &envelope, vec![first.clone(), own.clone()], None);
        assert!(!body_allowed(&destination, listed.to_string().as_bytes()));
        assert!(with_text_file(42, listed.as_object().unwrap()).is_none(), "another conversation");
        let whole = with_text_file(41, listed.as_object().unwrap()).unwrap();
        let sent: serde_json::Value = serde_json::from_str(&whole).unwrap();
        assert_eq!(sent["attachments"][0], listed["attachments"][0]);
        assert_eq!(
            sent["attachments"][1],
            serde_json::json!({"id": "8", "filename": &own.0, "uploaded_filename": &own.1})
        );
        assert!(body_allowed(&destination, whole.as_bytes()));
        assert!(!body_allowed(&destination, whole.as_bytes()), "used once");
    }

    #[test]
    fn an_edit_can_have_other_encrypted_files_than_its_message() {
        let edit = Route::Message(51, Some(9));
        let file = ("pc-AAAAAAAAAAAAAAAAAAAAAA-0.pcaf".to_owned(), "slot/pc".to_owned());
        let sealed = |envelope: &str, files: &[(String, String)], refiles| {
            note_authorized(Authorized {
                channel: 51,
                message: Some(9),
                digest: Sha256::digest(envelope).into(),
                files: files.to_vec(),
                refiles,
                transfer: None,
                made: Instant::now(),
            });
        };
        for files in [vec![file.clone()], Vec::new()] {
            let envelope = announcement();
            // Phoenix names the files the message keeps, or says nothing.
            for body in [
                serde_json::json!({"content": &envelope}),
                serde_json::json!({"content": &envelope, "attachments": [{"id": "5"}]}),
            ] {
                let body = body.as_object().unwrap();
                assert!(with_edited_files(51, 9, body).is_none());
                sealed(&envelope, &files, true);
                assert!(with_edited_files(51, 8, body).is_none() && with_edited_files(52, 9, body).is_none());
                let whole = with_edited_files(51, 9, body).unwrap();
                let sent: serde_json::Value = serde_json::from_str(&whole).unwrap();
                assert_eq!(sent["attachments"].as_array().unwrap().len(), files.len());
                assert!(!body_allowed(&Route::Message(51, Some(8)), whole.as_bytes()));
                assert!(!body_allowed(&Route::Message(51, None), whole.as_bytes()));
                assert!(body_allowed(&edit, whole.as_bytes()));
                assert!(!body_allowed(&edit, whole.as_bytes()), "used once");
            }
        }
        // An edit that keeps its message's files is left as it is, and one
        // sealed with a file never leaves without it.
        let envelope = announcement();
        let kept = serde_json::json!({"content": &envelope, "attachments": [{"id": "5"}]});
        sealed(&envelope, &[], false);
        assert!(with_edited_files(51, 9, kept.as_object().unwrap()).is_none());
        assert!(body_allowed(&edit, kept.to_string().as_bytes()));
        sealed(&envelope, std::slice::from_ref(&file), true);
        assert!(!body_allowed(&edit, kept.to_string().as_bytes()));
        // Nor may it name one beside those it keeps, or one without text.
        let named = serde_json::json!({"id": "0", "filename": &file.0, "uploaded_filename": &file.1});
        let both = serde_json::json!({"content": &envelope, "attachments": [{"id": "5"}, named]});
        assert!(!body_allowed(&edit, both.to_string().as_bytes()));
        assert!(!body_allowed(&edit, serde_json::json!({"attachments": [named]}).to_string().as_bytes()));
    }

    #[test]
    fn a_forward_becomes_a_message_holding_the_sealed_copy() {
        let forward = serde_json::json!({
            "content": "", "nonce": "1445678901234567890", "enforce_nonce": true, "tts": false, "flags": 0,
            "mobile_network_type": "unknown", "allowed_mentions": {"parse": []},
            "message_reference": {"type": 1, "channel_id": "20", "message_id": "30", "guild_id": "40"},
        });
        let body = forward.as_object().unwrap();
        assert_eq!(forwarded(body), Some((20, 30)));
        let envelope = announcement();
        let file = ("pc-AAAAAAAAAAAAAAAAAAAAAA-0.pcaf".to_owned(), "slot/pc".to_owned());
        let destination = Route::Message(11, None);
        // The forward itself never passes.
        assert!(!body_allowed(&destination, forward.to_string().as_bytes()));
        for files in [Vec::new(), vec![file]] {
            let copy = forward_body(body, &envelope, &files);
            let sent: serde_json::Value = serde_json::from_str(&copy).unwrap();
            assert_eq!(sent["content"], envelope.as_str());
            assert_eq!(sent["nonce"], "1445678901234567890");
            assert!(sent.get("message_reference").is_none() && sent.get("flags").is_none());
            assert_eq!(sent["attachments"].as_array().map_or(0, Vec::len), files.len());
            // Only what the gate sealed for this conversation passes, once.
            assert!(!body_allowed(&destination, copy.as_bytes()));
            authorize(11, None, &envelope, files.clone(), None);
            assert!(body_allowed(&destination, copy.as_bytes()));
            assert!(!body_allowed(&destination, copy.as_bytes()));
        }
        // A reply, or a forward that does not say of what, is not copied.
        for reference in [
            serde_json::json!({"type": 0, "channel_id": "20", "message_id": "30"}),
            serde_json::json!({"channel_id": "20", "message_id": "30"}),
            serde_json::json!({"type": 1, "message_id": "30"}),
            serde_json::json!({"type": 1, "channel_id": "x", "message_id": "30"}),
        ] {
            let body = serde_json::json!({"content": "", "message_reference": reference});
            assert_eq!(forwarded(body.as_object().unwrap()), None);
        }
    }

    #[test]
    fn typed_text_is_sealed_where_the_body_is_serialized() {
        let typed = serde_json::json!({
            "content": "hello", "enforce_nonce": true, "flags": 0,
            "mobile_network_type": "unknown", "nonce": "1445678901234567890", "tts": false,
        });
        let body = typed.as_object().unwrap();
        assert_eq!(unsealed_text(21, body), Some("hello"));
        let envelope = announcement();
        let sealed = sealed_body(body, &envelope, &[]);
        let sent: serde_json::Value = serde_json::from_str(&sealed).unwrap();
        assert_eq!(sent["content"], envelope.as_str());
        // Everything else of the message is kept: Phoenix matches Discord's
        // answer to its pending message by the nonce.
        for key in ["enforce_nonce", "flags", "mobile_network_type", "nonce", "tts"] {
            assert_eq!(sent[key], typed[key]);
        }
        let destination = Route::Message(21, None);
        assert!(!body_allowed(&destination, sealed.as_bytes()));
        // An envelope nothing sealed for this send is typed text like any
        // other; once sealed for it, it is left as it is.
        assert_eq!(unsealed_text(21, sent.as_object().unwrap()), Some(envelope.as_str()));
        authorize(21, None, &envelope, Vec::new(), None);
        assert_eq!(unsealed_text(21, sent.as_object().unwrap()), None);
        assert_eq!(unsealed_text(22, sent.as_object().unwrap()), Some(envelope.as_str()));
        assert!(body_allowed(&destination, sealed.as_bytes()));
        // A message with files is the body gate's, sealed whole or refused;
        // one without text has nothing to seal.
        let file = serde_json::json!({"id": "0", "filename": "photo.png", "uploaded_filename": "slot/photo.png"});
        for other in [
            serde_json::json!({"content": "hello", "attachments": [file]}),
            serde_json::json!({"content": "hello", "attachments": "photo.png"}),
            serde_json::json!({"content": ""}),
            serde_json::json!({"content": null}),
            serde_json::json!({"sticker_ids": ["1"]}),
        ] {
            assert_eq!(unsealed_text(21, other.as_object().unwrap()), None);
        }
        let reply = serde_json::json!({"content": "hello", "attachments": [], "message_reference": {"message_id": "1"}});
        assert_eq!(unsealed_text(21, reply.as_object().unwrap()), Some("hello"));
    }

    #[test]
    fn a_request_the_serializer_settled_is_left_alone_once() {
        POLLING.with(|polling| polling.set(0x5E77_1ED0));
        assert_eq!(take_settled(), None);
        settle_request(false);
        assert_eq!(take_settled(), Some(false));
        assert_eq!(take_settled(), None);
        // The future's next request replaces what was noted of its last.
        settle_request(false);
        settle_request(true);
        assert_eq!(take_settled(), Some(true));
        assert_eq!(take_settled(), None);
        // Without the executor's future nothing says which request is built.
        POLLING.with(|polling| polling.set(0));
        settle_request(true);
        assert_eq!(take_settled(), None);
    }

    #[test]
    fn a_body_the_serializer_passed_is_not_checked_twice() {
        let body = br#"{"content":"x","nonce":"77000000000000000001"}"#;
        assert!(!was_checked(body));
        mark_checked(body);
        assert!(!was_checked(br#"{"content":"y","nonce":"77000000000000000001"}"#));
        assert!(was_checked(body));
        assert!(!was_checked(body));
    }

    #[test]
    fn without_a_route_only_ciphertext_is_let_go() {
        let envelope = announcement();
        let sealed = serde_json::json!({"content": &envelope, "attachments": [{"id": "0"}]}).to_string();
        assert!(!unrouted_plain(sealed.as_bytes()));
        assert!(!unrouted_plain(br#"{"content":""}"#));
        assert!(!unrouted_plain(br#"{"flags":4}"#));
        assert!(!unrouted_plain(br#"{"content":"","attachments":[],"message_reference":{"message_id":"1"}}"#));
        for body in [
            r#"{"content":"hello"}"#,
            r#"{"content":null}"#,
            r#"{"content":"","attachments":[{"id":"0","filename":"a.png","uploaded_filename":"slot/a"}]}"#,
            r#"{"attachments":[{"id":"0"}]}"#,
            r#"{"files":[{"id":"0","filename":"a.png","file_size":3}]}"#,
            r#"{"content":"","message_reference":{"type":1,"channel_id":"2","message_id":"3"}}"#,
            "not json",
        ] {
            assert!(unrouted_plain(body.as_bytes()), "{body}");
        }
    }

    #[test]
    fn an_edit_carries_only_an_envelope_sealed_for_its_message() {
        let edit = Route::Message(4, Some(9));
        let envelope = announcement();
        let body = serde_json::json!({"content": &envelope}).to_string();
        assert!(!body_allowed(&edit, body.as_bytes()));
        // Sealed for another message, a new message or another conversation.
        authorize(4, Some(8), &envelope, Vec::new(), None);
        authorize(4, None, &envelope, Vec::new(), None);
        authorize(5, Some(9), &envelope, Vec::new(), None);
        assert!(!body_allowed(&edit, body.as_bytes()));
        authorize(4, Some(9), &envelope, Vec::new(), None);
        // Nor can an edit's envelope be sent as a new message.
        assert!(!body_allowed(&Route::Message(6, None), body.as_bytes()));
        assert!(body_allowed(&edit, body.as_bytes()));
        assert!(!body_allowed(&edit, body.as_bytes()));
        assert!(!body_allowed(&edit, br#"{"content":"hello"}"#));
        // A refused edit's emptied text must not wipe the old envelope.
        assert!(!body_allowed(&edit, br#"{"content":""}"#));
        // Without text nothing is said: an embed hidden, the files kept.
        assert!(body_allowed(&edit, br#"{"flags":4}"#));
        assert!(body_allowed(&edit, br#"{"attachments":[{"id":"5"}]}"#));
        authorize(4, Some(9), &envelope, Vec::new(), None);
        let kept = serde_json::json!({"content": &envelope, "attachments": [{"id": "5"}]}).to_string();
        assert!(body_allowed(&edit, kept.as_bytes()));
        for body in [
            r#"{"attachments":[{"id":"5","filename":"secret.txt"}]}"#,
            r#"{"attachments":[{"id":"0","filename":"a.pcaf","uploaded_filename":"slot/a"}]}"#,
            r#"{"attachments":[{"id":"5","description":"secret"}]}"#,
            r#"{"embeds":[{"title":"secret"}]}"#,
        ] {
            assert!(!body_allowed(&edit, body.as_bytes()));
        }
    }

    #[test]
    fn a_body_without_text_is_still_found_and_checked() {
        // Each of these says something, and none is ciphertext.
        for body in [
            r#"{"embeds":[{"title":"secret"}]}"#,
            r#"{"poll":{"question":{"text":"secret"}}}"#,
            r#"{"message_reference":{"type":1,"message_id":"5"}}"#,
            r#"{"components":[{"type":10,"content":"secret"}]}"#,
            r#"{"message_snapshots":[{"message":{"content":"secret"}}]}"#,
            r#"{"activity":{"type":1,"party_id":"secret"}}"#,
        ] {
            assert!(is_message_json(body.as_bytes()), "{body}");
            assert!(!body_allowed(&Route::Message(4, None), body.as_bytes()), "{body}");
            assert!(!body_allowed(&Route::Message(4, Some(9)), body.as_bytes()), "{body}");
        }
        // Every field the boundary knows marks a body as a message's.
        for field in MESSAGE_FIELDS {
            assert!(is_message_json(format!(r#"{{"{field}":null}}"#).as_bytes()), "{field}");
            assert!(body_allowed(&Route::Message(4, None), format!(r#"{{"{field}":null}}"#).as_bytes()), "{field}");
        }
        assert!(!is_message_json(br#"{"limit":50}"#));
        assert!(!is_message_json(br#"["content"]"#));
    }

    /// A JSON object as Phoenix's `serde_json` lays one out: the entries'
    /// `Vec`, each entry a key `String`, the value, then a hash.
    #[repr(C)]
    struct Entry {
        key: String,
        tag: usize,
        text: String,
        rest: [usize; 6],
    }

    #[test]
    fn an_edit_body_gives_up_its_text() {
        assert_eq!(std::mem::size_of::<Entry>(), ENTRY);
        assert_eq!(std::mem::size_of::<String>(), 24);
        // `String`'s fields are capacity, pointer, length here, as read.
        let probe = String::with_capacity(40);
        let words: [usize; 3] = unsafe { std::mem::transmute_copy(&probe) };
        if words != [probe.capacity(), probe.as_ptr() as usize, 0] {
            return;
        }
        let entry = |key: &str, tag: usize, text: &str| Entry { key: key.into(), tag, text: text.into(), rest: [0; 6] };
        let entries = vec![
            entry("flags", VALUE_STRING - 1, ""),
            entry("content", VALUE_STRING, "hello"),
        ];
        let object: [usize; 3] = [entries.capacity(), entries.as_ptr() as usize, entries.len()];
        let content = object_string(object.as_ptr() as usize, "content").unwrap();
        assert_eq!(text_at(content).as_deref(), Some("hello"));
        // A number is not text, and a string is not an object.
        assert_eq!(object_string(object.as_ptr() as usize, "flags"), None);
        assert_eq!(object_string(object.as_ptr() as usize, "nonce"), None);
        let string: [usize; 3] = [VALUE_STRING, entries.as_ptr() as usize, 2];
        assert_eq!(object_string(string.as_ptr() as usize, "content"), None);
    }

    #[test]
    fn a_route_is_read_from_the_executor_future() {
        let path = "/channels/12/messages/34";
        let mut future = vec![0usize; FUTURE_WINDOW / 8];
        // Nothing past the request description either.
        let request = vec![0usize; (ROUTE + 24) / 8 + 1];
        let request = request.as_ptr() as usize;
        assert!(request_paths(request).is_empty());
        POLLING.with(|polling| polling.set(future.as_ptr() as usize));
        assert!(request_paths(request).is_empty());
        future[FUTURE_ROUTES[0] / 8] = path.as_ptr() as usize;
        future[FUTURE_ROUTES[0] / 8 + 1] = path.len();
        assert_eq!(request_paths(request), [path]);
        // Elsewhere in another build's future.
        future[FUTURE_ROUTES[0] / 8] = 0;
        future[0x130 / 8] = path.as_ptr() as usize;
        future[0x130 / 8 + 1] = path.len();
        assert_eq!(request_paths(request), [path]);
        // Text that is no route is not one.
        let other = "channels";
        future[0x130 / 8] = other.as_ptr() as usize;
        future[0x130 / 8 + 1] = other.len();
        assert!(request_paths(request).is_empty());
        POLLING.with(|polling| polling.set(0));
    }

    #[test]
    fn a_route_is_read_from_past_the_request_description() {
        let path = String::from("/channels/12/messages");
        let mut request = vec![0usize; (ROUTE + 24) / 8 + 1];
        // A send's `String`, then an edit's pointer and length.
        request[ROUTE / 8] = path.capacity();
        request[ROUTE / 8 + 1] = path.as_ptr() as usize;
        request[ROUTE / 8 + 2] = path.len();
        assert_eq!(request_paths(request.as_ptr() as usize), [path.as_str()]);
        request[ROUTE / 8] = request.as_ptr() as usize;
        assert_eq!(request_paths(request.as_ptr() as usize), [path.as_str()]);
    }

    #[test]
    fn photos_and_audio_in_iso_media_are_not_taken_for_movies() {
        assert_eq!(sniff(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"), Some("image/heic"));
        assert_eq!(sniff(b"\0\0\0\x14ftypmif1\0\0\0\0heic"), Some("image/heic"));
        assert_eq!(sniff(b"\0\0\0\x14ftypmif1\0\0\0\0mif1"), Some("image/heif"));
        assert_eq!(sniff(b"\0\0\0\x18ftypavif\0\0\0\0mif1avif"), Some("image/avif"));
        assert_eq!(sniff(b"\0\0\0\x18ftypmif1\0\0\0\0mif1avif"), Some("image/avif"));
        assert_eq!(sniff(b"\0\0\0\x18ftypM4A \0\0\0\0M4A isom"), Some("audio/mp4"));
        assert_eq!(sniff(b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2"), Some("video/mp4"));
        assert_eq!(sniff(b"\0\0\0\x14ftypqt  \0\0\x02\0qt  "), Some("video/quicktime"));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some("image/png"));
        assert_eq!(sniff(b"\0\0\0\x07ftypheic"), None);
    }


}
