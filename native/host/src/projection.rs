//! Native message projection for Secure Messaging (decrypted text, native
//! attachments for images/videos/audio/files) plus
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
use iced_x86::{Code, FlowControl, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Detour, Image, Pattern, hook::Function};
use serde::Deserialize;
use serde_json::Value;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    ffi::c_void,
    sync::{
        Condvar, LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(crate) mod preview;

pub(crate) const MESSAGE_FIELDS_ANCHOR: &[u8] =
    b"Messagemembertimestampttsreactionsnoncewebhook_id";
/// The element ID format of a message row; only the row renderer loads it.
pub(crate) const ROW_ANCHOR: &[u8] = b"chat-visit-{}";
/// What the message content builder shows for a reply to a deleted message.
const DELETED_REPLY: &[u8] = b"[Original Message Deleted]";
/// The format template of the error logged when the media viewer is asked
/// for a message the store does not hold. The function that logs it calls
/// the viewer's content builder.
pub(crate) const VIEWER_NOT_CACHED: &[u8] = b"\x08message \xc0\x0e is not cached";
/// The source file of the content builder, as its panic locations name it.
const VIEWER_SOURCE: &[u8] = b"media_viewer.rs";

/// The row renderer's entry: eight pushes, `__chkstk` for its frame, `sub
/// rsp, rax` and `lea rbp, [rsp + 0x80]`.
const ROW_ENTRY: Pattern = Pattern::new(
    "55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8 ?? ?? ?? ?? 48 29 C4 48 8D AC 24 80 00 00 00",
);
const EQUAL_PROLOGUE: Pattern = Pattern::new("56 57 48 83 EC 28 48 89 D6 48 89 CF E8");
const ARC_COPY_2A0: Pattern = Pattern::new("B9 A0 02 00 00 F3 A4");
const ARC_ALLOC_2B0: Pattern = Pattern::new("BA B0 02 00 00");
const SIZE_2A0: Pattern = Pattern::new("41 B8 A0 02 00 00");
const ARC_COPY_2B0: Pattern = Pattern::new("B9 B0 02 00 00 F3 A4");
const ARC_ALLOC_2C0: Pattern = Pattern::new("BA C0 02 00 00");
const SIZE_2B0: Pattern = Pattern::new("41 B8 B0 02 00 00");

/// Field offsets inside Phoenix's `Message` and `ArcInner<User>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MessageLayout {
    pub(crate) is_v2: bool,
    pub(crate) message_size: usize,
    pub(crate) attachments: usize,
    pub(crate) embeds: usize,
    pub(crate) stickers: usize,
    pub(crate) nonce: usize,
    pub(crate) author: usize,
    pub(crate) content: usize,
    pub(crate) message_id: usize,
    pub(crate) channel_id: usize,
    pub(crate) flags: usize,
    pub(crate) pinned: usize,
    pub(crate) kind: usize,
    pub(crate) user_id: usize,
    pub(crate) user_name: usize,
    pub(crate) user_global_name: usize,
}

/// Phoenix 0.1.0.2208 / 0.1.0.2498 (`sizeof(Message) == 0x2a0`).
pub(crate) const LAYOUT_V1: MessageLayout = MessageLayout {
    is_v2: false,
    message_size: 0x2a0,
    attachments: 0x90,
    embeds: 0xa8,
    stickers: 0xd8,
    nonce: 0x168,
    author: 0x1c0,
    content: 0x1c8,
    message_id: 0x1d8,
    channel_id: 0x1e0,
    flags: 0x200,
    pinned: 0x29a,
    kind: 0x29d,
    user_id: 0x50,
    user_name: 0x40,
    user_global_name: 0x58,
};

/// Phoenix 2.0.100863 (`sizeof(Message) == 0x2b0`).
pub(crate) const LAYOUT_V2: MessageLayout = MessageLayout {
    is_v2: true,
    message_size: 0x2b0,
    attachments: 0xa0,
    embeds: 0xb8,
    stickers: 0xe8,
    nonce: 0x178,
    author: 0x1d0,
    content: 0x1d8,
    message_id: 0x1e8,
    channel_id: 0x1f0,
    flags: 0x210,
    pinned: 0x2a8,
    kind: 0x2ab,
    user_id: 0x38,
    user_name: 0x28,
    user_global_name: 0x40,
};

const MAX_MESSAGE_SIZE: usize = 0x2b0;
const MAX_PREPARED: usize = 0x1000;
/// Active build's `Message` layout (`false` = V1, `true` = V2); set at startup.
static ACTIVE_V2: AtomicBool = AtomicBool::new(false);

pub(crate) fn message_layout() -> &'static MessageLayout {
    if ACTIVE_V2.load(Ordering::Acquire) {
        &LAYOUT_V2
    } else {
        &LAYOUT_V1
    }
}

pub(crate) fn set_message_layout(v2: bool) {
    ACTIVE_V2.store(v2, Ordering::Release);
}

/// 2.0.101652 moved the message from 0x7b8 to 0x7c8, and 2.0.101989 to
/// 0x7e0. Keep the earlier slots and validate the contents of every
/// candidate.
const ROW_MESSAGE_101652: usize = 0x7c8;
const ROW_MESSAGE_101989: usize = 0x7e0;
/// Where rows have kept their `Arc<Message>`: 0x7c0 up to 0.1.0.2498,
/// 0x7d0 in 2.0.100863, 0x7b8 in 2.0.101321, then the two above.
const ROW_MESSAGE_FIELDS: [usize; 5] = [ROW_MESSAGE_101989, ROW_MESSAGE_101652, 0x7b8, 0x7d0, 0x7c0];
/// The field message rows keep their message in: the one the row renderer
/// reads, then the one the last row was found to use. 0 before either.
static ROW_MESSAGE_FIELD: AtomicUsize = AtomicUsize::new(0);

/// Which of the known fields the row renderer keeps its `Arc<Message>` in,
/// and that message's layout: the field it loads a pointer from and then
/// reads a message's ID, channel ID and author through, at one layout's
/// offsets past the arc's counts.
///
/// A field is not enough on its own. Rows read others among these too:
/// 0x7d0 is an ID since 2.0.101321, 2.0.101652 also loads 0x7e0, and
/// 2.0.101989 reads a byte at 0x7c0, where 0.1.0.2208 and 2498 kept the
/// message and loaded 0x7e0 besides.
fn row_message_field(body: &[Instruction]) -> Result<(usize, &'static MessageLayout), String> {
    let fields = code::argument_fields(body, Register::RDX);
    let mut found = Vec::new();
    for field in ROW_MESSAGE_FIELDS.into_iter().filter(|field| fields.contains(field)) {
        let loads = body.iter().enumerate().filter(|(_, op)| {
            op.code() == Code::Mov_r64_rm64
                && op.op1_kind() == OpKind::Memory
                && op.memory_index() == Register::None
                && !matches!(op.memory_base(), Register::RSP | Register::RBP | Register::RIP)
                && op.memory_displacement64() == field as u64
        });
        for (at, load) in loads {
            let read = code::argument_fields(&body[at + 1..], load.op0_register());
            let layouts: Vec<_> = [&LAYOUT_V2, &LAYOUT_V1]
                .into_iter()
                .filter(|layout| {
                    [layout.message_id, layout.channel_id, layout.author]
                        .iter()
                        .all(|offset| read.contains(&(16 + offset)))
                })
                .collect();
            if !layouts.is_empty() {
                found.extend(layouts.into_iter().map(|layout| (field, layout)));
                break;
            }
        }
    }
    match found[..] {
        [one] => Ok(one),
        [] => Err("message row no longer reads its message".into()),
        _ => Err(format!("message row reads {} messages", found.len())),
    }
}

/// The `Arc<Message>` the row `this` draws, as the address of the field
/// holding it and the arc. Found by what the field holds, through reads
/// that cannot fault: a row of another kind, or a build that has moved the
/// field, has none, and draws as Phoenix has it.
pub(crate) fn row_message_slot(this: *const c_void) -> Option<(usize, usize)> {
    let this = this as usize;
    if this < 0x10000 {
        return None;
    }
    let known = ROW_MESSAGE_FIELD.load(Ordering::Relaxed);
    let candidates = std::iter::once(known)
        .filter(|&field| field != 0)
        .chain(ROW_MESSAGE_FIELDS.into_iter().filter(move |&field| field != known));
    for field in candidates {
        let Some(arc) = protoncord_hook::memory::read_usize(this.checked_add(field)?) else {
            continue;
        };
        if is_message_arc(arc) {
            if field != known {
                ROW_MESSAGE_FIELD.store(field, Ordering::Relaxed);
                crate::log("projection", "INFO", &format!("message rows keep their message at {field:#x}"));
            }
            return Some((this + field, arc));
        }
    }
    None
}

/// The `Message` the row `this` draws: [`row_message_slot`]'s arc, past
/// its counts.
pub(crate) fn row_message(this: *const c_void) -> Option<*const u8> {
    row_message_slot(this).map(|(_, arc)| (arc + 16) as *const u8)
}

/// Whether `arc` points at a live `ArcInner<Message>`: all of it readable,
/// its counts sane, its message and channel IDs snowflakes and its author
/// an arc.
fn is_message_arc(arc: usize) -> bool {
    if arc < 0x10000 || arc % 8 != 0 {
        return false;
    }
    let layout = message_layout();
    let Some(bytes) = protoncord_hook::memory::read(arc, 16 + layout.message_size) else {
        return false;
    };
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
    let counted = |count: u64| (1..1 << 32).contains(&count);
    let snowflake = |id: u64| (1 << 32..1 << 62).contains(&id);
    counted(word(0))
        && counted(word(8))
        && snowflake(word(16 + layout.message_id))
        && snowflake(word(16 + layout.channel_id))
        && word(16 + layout.author) >= 0x10000
}

/// Whether `callee` is `Message::clone(out, &message)`: a long function that
/// counts up the author and the text it shares with the message, and hands
/// its vectors on to be cloned. Its length alone does not tell it apart:
/// since 2.0.102306 the row also calls a comparison of two styles, longer
/// still.
fn clones_message(image: &Image, callee: usize, layout: &MessageLayout) -> bool {
    let long = image.function(callee).is_some_and(|(start, end)| start == callee && end - start > 7000);
    long && code::function(image, callee).is_some_and(|body| {
        let field = |op: &Instruction| {
            let base = op.memory_base();
            (base.is_gpr64() && !matches!(base, Register::RSP | Register::RBP) && op.memory_index() == Register::None)
                .then(|| op.memory_displacement64() as usize)
        };
        let shares = |part: usize| {
            body.iter().enumerate().any(|(at, op)| {
                op.mnemonic() == Mnemonic::Inc
                    && op.has_lock_prefix()
                    && code::displacement(op, op.memory_base()) == Some(0)
                    && code::last_write(&body, at, op.memory_base()).is_some_and(|from| {
                        body[from].code() == Code::Mov_r64_rm64
                            && body[from].op1_kind() == OpKind::Memory
                            && field(&body[from]) == Some(part)
                    })
            })
        };
        let hands_on = |part: usize| {
            body.iter().any(|op| {
                op.mnemonic() == Mnemonic::Lea && op.op0_register() == Register::RDX && field(op) == Some(part)
            })
        };
        [layout.author, layout.content].into_iter().all(shares)
            && [layout.attachments, layout.embeds, layout.stickers].into_iter().all(hands_on)
    })
}

fn has_arc_message_new(image: &Image, callee: usize, layout: &MessageLayout) -> bool {
    let inline = if layout.is_v2 {
        has(image, callee, ARC_COPY_2B0) && has(image, callee, ARC_ALLOC_2C0)
    } else {
        has(image, callee, ARC_COPY_2A0) && has(image, callee, ARC_ALLOC_2B0)
    };
    inline || (layout.is_v2
        && image.function(callee).is_some_and(|(start, end)| start == callee && end - start < 160)
        && code::function(image, callee).is_some_and(|body| copies_arc(&body, layout.message_size)))
}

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
/// `fn(row_ctx) -> &context`: the context the row prepares messages with.
type ContextFn = unsafe extern "C" fn(Ptr) -> *const u8;
/// `fn(row_ctx) -> stamp`.
type StampFn = unsafe extern "C" fn(Ptr) -> u64;
/// `<dyn Any>::type_id(&self)`, returned through `out`.
type TypeIdFn = unsafe extern "C" fn(*mut [u8; 16], Ptr);
/// Frees a `Box<PreparedMessage>` whose value was moved out: `fn(&box)`.
type FreeBoxFn = unsafe extern "C" fn(*mut usize);
type DeallocFn = unsafe extern "C" fn(*mut u8, usize, usize);

/// Phoenix either passes the box by reference to a drop helper or
/// deallocates the moved-out allocation with its size and alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release<B, A> {
    Box(B),
    Allocation(A),
}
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
    pub(crate) layout: &'static MessageLayout,
    /// The field of the row its renderer keeps the message in.
    row_field: usize,
    ops: Option<OpsAddrs>,
    /// Absent without projection. A failure leaves rows projecting and only
    /// the media viewer unable to open what they show.
    viewer: Option<Result<usize, String>>,
}

impl Plan {
    pub(crate) fn viewer_check(&self) -> Option<Result<(), &str>> {
        self.viewer.as_ref().map(|viewer| viewer.as_ref().map(|_| ()).map_err(String::as_str))
    }
}

struct OpsAddrs {
    parse_message: usize,
    drop_message: usize,
    clone_message: usize,
    arc_message_new: usize,
    arc_prepared_new: usize,
    prepared: Prepared,
}

/// How the row renderer builds a `PreparedMessage`, read from its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Prepared {
    prepare: PrepareAt,
    /// `post_prepare_media(ptr, len)`, given the media `Vec` at `media`.
    post: usize,
    size: usize,
    media: usize,
    /// The function giving the row context's prepare context, and where the
    /// theme is in that.
    context: usize,
    theme: usize,
    stamp: StampAt,
    /// Where the client context is in the app context.
    client: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepareAt {
    /// `prepare(out, &Message, ctx0, ctx1, client, theme, stamp)` (2208).
    Direct(usize),
    /// `lookup(&Message, ctx0, ctx1, client, theme, stamp)` returns an
    /// `Option<Box<dyn Any>>`, a `PreparedMessage` once its type ID matches
    /// (2498).
    Boxed {
        lookup: usize,
        type_id: [u8; 16],
        type_id_slot: usize,
        free: Release<usize, usize>,
    },
}

/// The stamp argument: a field of the row context (2208) or what one of
/// its methods returns (2498).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StampAt {
    Field(usize),
    Call(usize),
}

#[derive(Clone, Copy)]
enum Prepare {
    Direct(PrepareMessageFn),
    Boxed {
        lookup: usize,
        type_id: [u8; 16],
        type_id_slot: usize,
        free: Release<FreeBoxFn, DeallocFn>,
    },
}

#[derive(Clone, Copy)]
enum Stamp {
    Field(usize),
    Call(StampFn),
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
    prepare: Prepare,
    post_prepare: PostPrepareMediaFn,
    arc_prepared_new: ArcNewFn,
    context: ContextFn,
    theme: usize,
    stamp: Stamp,
    client: usize,
    prepared_size: usize,
    media: usize,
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

/// The message row renderer: the function that loads [`ROW_ANCHOR`], and
/// whose checked shape [`row`] gives.
pub(crate) fn find_row(anchors: &settings::Anchors) -> Site {
    let image = anchors.image;
    unique(
        anchors
            .functions_loading(ROW_ANCHOR)
            .into_iter()
            .filter(|&site| row(image, site).is_ok()),
        "message row renderer",
    )
}

/// The row renderer's code, frame size, and detected `Message` layout, if it is
/// `fn(out, this, prepared, _, row_ctx, _, _, app_cx, ...)` reading the row's
/// `Arc<Message>` from `this`.
pub(crate) fn row_with_layout(
    image: &Image,
    row: usize,
) -> Result<(code::Body, usize, &'static MessageLayout), String> {
    row_parts(image, row).map(|(body, frame, layout, _)| (body, frame, layout))
}

/// [`row_with_layout`], and the field of the row its message is in.
fn row_parts(image: &Image, row: usize) -> Result<(code::Body, usize, &'static MessageLayout, usize), String> {
    if !at(image, row, ROW_ENTRY) {
        return Err("message row ABI changed".into());
    }
    let frame = image.read_u32(row + 13).ok_or("message row is missing")? as usize;
    let body = code::function(image, row).ok_or("message row is missing")?;
    let (field, layout) = row_message_field(&body)?;
    Ok((body, frame, layout, field))
}

pub(crate) fn row(image: &Image, row: usize) -> Result<(code::Body, usize), String> {
    row_with_layout(image, row).map(|(body, frame, _)| (body, frame))
}

/// Where the row renderer's stack argument `index` (from 0) is, from rbp:
/// past eight pushes, the frame, the return address and the shadow space,
/// with rbp 0x80 above rsp.
fn row_argument(frame: usize, index: usize) -> u64 {
    (frame + 8 * 8 + 8 + 8 * index - 0x80) as u64
}

/// Whether `register` holds the row context (the fifth argument) just
/// before `body[index]`: loaded from its slot, directly or through copies.
fn holds_row_context(body: &[Instruction], index: usize, register: Register, frame: usize) -> bool {
    holds_argument(body, index, register, row_argument(frame, 4))
}

fn holds_argument(body: &[Instruction], index: usize, register: Register, slot: u64) -> bool {
    let Some(write) = code::last_write(body, index, register) else {
        return false;
    };
    let load = &body[write];
    if load.code() == Code::Mov_r64_rm64 && load.op1_kind() == OpKind::Memory {
        return load.memory_base() == Register::RBP
            && load.memory_index() == Register::None
            && load.memory_displacement64() == slot;
    }
    load.mnemonic() == Mnemonic::Mov
        && load.op0_kind() == OpKind::Register
        && load.op1_kind() == OpKind::Register
        && load.op1_register().is_gpr64()
        && load.op1_register() != register
        && holds_argument(body, write, load.op1_register(), slot)
}

fn is_call(instruction: &Instruction) -> Option<usize> {
    (instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64)
        .then(|| instruction.near_branch64() as usize)
}

/// `mov r64, [base + disp]`, as `(register, base, disp)`.
fn load(instruction: &Instruction) -> Option<(Register, Register, u64)> {
    (instruction.code() == Code::Mov_r64_rm64
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_index() == Register::None)
        .then(|| {
            (
                instruction.op0_register(),
                instruction.memory_base(),
                instruction.memory_displacement64(),
            )
        })
}

/// The row passes the cache entry past what the comparison has no use for:
/// its first word, and since 2.0.102306 also the pointer after it, to what
/// the row's body was last built from. Since 2.0.101652 it keeps the cache
/// in a separate register and uses a non-destructive lea: from r14 there,
/// from rdi in 2.0.101989 and 2.0.102306.
fn cache_argument(before: &Instruction) -> bool {
    before.op0_register() == Register::RCX
        && match before.code() {
            Code::Add_rm64_imm8 => before.immediate(1) == 8,
            Code::Lea_r64_m => {
                before.memory_base().is_gpr64()
                    && !matches!(before.memory_base(), Register::RSP | Register::RBP)
                    && before.memory_index() == Register::None
                    && matches!(before.memory_displacement64(), 8 | 0x10)
            }
            _ => false,
        }
}

/// The row's comparison of its cached state with the row context: a call
/// to a function with [`EQUAL_PROLOGUE`], given the cache as
/// [`cache_argument`] has it, whose result is tested at once.
fn equality(image: &Image, body: &[Instruction]) -> Result<usize, String> {
    let found = body.iter().enumerate().filter_map(|(index, instruction)| {
        let target = is_call(instruction)?;
        let before = &body[index.saturating_sub(3)..index];
        let adds = code::last_write(before, before.len(), Register::RCX)
            .is_some_and(|write| cache_argument(&before[write]));
        let tested = body[index + 1..(index + 3).min(body.len())].iter().any(|after| {
            after.code() == Code::Test_rm8_r8
                && after.op0_register() == Register::AL
                && after.op1_register() == Register::AL
        });
        (adds && tested && at(image, target, EQUAL_PROLOGUE)).then_some(target)
    });
    match unique(found, "message row comparison") {
        Ok(equal) => Ok(equal),
        Err(_) => Err("message row cache comparison changed".into()),
    }
}

fn moves_pointer(op: &Instruction, dest: Register, src: Register) -> bool {
    op.code() == Code::Mov_rm64_r64 && op.op0_register() == dest && op.op1_register() == src
}

/// Since 2.0.101652 a boxed `PreparedMessage` is moved out with memcpy, and
/// the next call releases exactly the same pointer, with the same length and
/// 8-byte alignment. Gives the length, the register holding the box and the
/// function releasing it.
///
/// What each call is given is read from the last write of its argument
/// registers in the straight run of code before it, not from a fixed run of
/// instructions: the destination is r15 in 2.0.101652 and r14 in 2.0.101989,
/// both set earlier, and a frame buffer whose address 2.0.102180 takes
/// between the length and the copy.
fn boxed_copy(body: &[Instruction], copy: usize) -> Option<(usize, Register, usize)> {
    is_call(body.get(copy)?)?;
    let leaves = |op: &Instruction| op.flow_control() != FlowControl::Next;
    let start = body[..copy].iter().rposition(leaves).map_or(0, |at| at + 1);
    let release = copy + 1 + body[copy + 1..].iter().position(leaves)?;
    let free = is_call(&body[release])?;
    let given = |from: usize, call: usize, register: Register| {
        let run = &body[from..call];
        code::last_write(run, run.len(), register).map(|at| &run[at])
    };
    let length = given(start, copy, Register::R8)?;
    if length.code() != Code::Mov_r32_imm32 {
        return None;
    }
    let size = length.immediate(1) as usize;
    let from = given(start, copy, Register::RDX)?;
    let source = from.op1_register();
    let destination = given(start, copy, Register::RCX)?;
    let apart = match destination.code() {
        Code::Mov_rm64_r64 => destination.op1_register() != source,
        Code::Lea_r64_m => destination.memory_base() == Register::RBP,
        _ => false,
    };
    (apart
        && moves_pointer(from, Register::RDX, source)
        && !matches!(source, Register::RSP | Register::RBP)
        // The box stays in its register over the copy. A call counts as a
        // write of the volatile registers, so it is one of the others.
        && code::last_write(body, release, source).is_none_or(|write| write < start)
        && sets_size(given(copy + 1, release, Register::RDX)?, Register::EDX, size)
        && sets_size(given(copy + 1, release, Register::R8)?, Register::R8D, 8)
        && moves_pointer(given(copy + 1, release, Register::RCX)?, Register::RCX, source))
        .then_some((size, source, free))
}

/// How the row renderer prepares a message when it does not take the one it
/// is given. It hands the prepared media to `post_prepare_media(ptr, len)`
/// and copies the whole `PreparedMessage` out with `rep movsb` or memcpy.
/// Before that it either calls `prepare(out, ...)` on a frame buffer
/// (2208), or gets a `Box<dyn Any>` from a lookup and checks its type ID
/// (2498).
fn prepared(image: &Image, body: &[Instruction], frame: usize) -> Result<Prepared, String> {
    let changed = |what: &str| format!("message row {what} changed");
    // The copy, the call just before it and the media loads for that call.
    let copies: Vec<(usize, usize, usize, usize)> = body
        .iter()
        .enumerate()
        .filter_map(|(copy, op)| {
            let window = copy.saturating_sub(8)..copy;
            let (size, source) = if op.mnemonic() == Mnemonic::Movsb && op.has_rep_prefix() {
                let size = body[window.clone()].iter().rev().find_map(|instruction| {
                    (instruction.code() == Code::Mov_r32_imm32 && instruction.op0_register() == Register::ECX)
                        .then(|| instruction.immediate(1) as usize)
                })?;
                (size, None)
            } else {
                is_call(op)?;
                let (size, source, _) = boxed_copy(body, copy)?;
                (size, Some(source))
            };
            let post = window.rev().find(|&at| is_call(&body[at]).is_some())?;
            let rcx = load(&body[code::last_write(body, post, Register::RCX)?])?;
            let rdx = load(&body[code::last_write(body, post, Register::RDX)?])?;
            (source.is_none_or(|base| base == rcx.1)
                && rcx.1 == rdx.1
                && rdx.2 == rcx.2.wrapping_add(8)
                && (0x400..=MAX_PREPARED).contains(&size))
                .then_some((copy, post, size, rcx.2 as usize))
        })
        .collect();
    // Only one of them copies out a message the row prepared.
    let (prepared, failed): (Vec<_>, Vec<_>) = copies
        .into_iter()
        .map(|(copy, post, size, media)| prepare_at(image, body, copy, post, size, media))
        .partition(Result::is_ok);
    let (prepare, first, post, size, media) = match (prepared.as_slice(), failed.first()) {
        ([Ok(found)], _) => *found,
        ([], Some(Err(why))) => return Err(why.clone()),
        _ => return Err(changed("prepare")),
    };
    // The prepare context comes from a method of the row context; the
    // theme is copied out with movdqu or, in 2.0.101652, a pair of
    // ascending movups loads. Take the start of the full 32-byte value.
    let theme_load = theme_start(&body[first.saturating_sub(40)..first])
        .map(|at| at + first.saturating_sub(40))
        .ok_or(changed("prepare context"))?;
    let theme = body[theme_load].memory_displacement64() as usize;
    let accessor = body[..theme_load]
        .iter()
        .rposition(|instruction| is_call(instruction).is_some())
        .ok_or(changed("prepare context"))?;
    if !holds_row_context(body, accessor, Register::RCX, frame) {
        return Err(changed("prepare context"));
    }
    let context = is_call(&body[accessor]).ok_or(changed("prepare context"))?;
    let stamp = stamp(body, accessor, first, frame).ok_or(changed("prepare stamp"))?;
    let client = client(image, body, frame).ok_or(changed("client context"))?;
    Ok(Prepared {
        prepare,
        post: is_call(&body[post]).ok_or(changed("prepare"))?,
        size,
        media,
        context,
        theme,
        stamp,
        client,
    })
}

fn theme_start(body: &[Instruction]) -> Option<usize> {
    let context = |op: &Instruction| {
        op.memory_base() == Register::RAX && op.memory_index() == Register::None
    };
    (0..body.len()).rev().find(|&at| {
        let op = &body[at];
        if !context(op) {
            return false;
        }
        match op.code() {
            Code::Movdqu_xmm_xmmm128 => true,
            Code::Movups_xmm_xmmm128 => body.get(at + 1).is_some_and(|next| {
                context(next)
                    && next.code() == op.code()
                    && next.op0_register() != op.op0_register()
                    && op.memory_displacement64().checked_add(16) == Some(next.memory_displacement64())
            }),
            _ => false,
        }
    })
}

/// What the call before the copy at `copy` is: `prepare(out, ...)` writing
/// the buffer copied, or the lookup whose box the media are read from. As
/// `(prepare, its index, post_prepare_media's index, size, media offset)`.
fn prepare_at(
    image: &Image,
    body: &[Instruction],
    copy: usize,
    post: usize,
    size: usize,
    media: usize,
) -> Result<(PrepareAt, usize, usize, usize, usize), String> {
    let changed = |what: &str| format!("message row {what} changed");
    let base = load(&body[code::last_write(body, post, Register::RCX).ok_or(changed("prepare"))?])
        .ok_or(changed("prepare"))?
        .1;
    let first = body[..post]
        .iter()
        .rposition(|instruction| is_call(instruction).is_some())
        .ok_or(changed("prepare"))?;
    let target = is_call(&body[first]).ok_or(changed("prepare"))?;
    let (prepare, first, media) = if base == Register::RBP {
        // The copy's source is the buffer `prepare` wrote.
        let source = &body[code::last_write(body, copy, Register::RSI).ok_or(changed("prepare"))?];
        if source.code() != Code::Lea_r64_m || source.memory_base() != Register::RBP {
            return Err(changed("prepare"));
        }
        let buffer = source.memory_displacement64();
        let out = &body[code::last_write(body, first, Register::RCX).ok_or(changed("prepare"))?];
        if out.code() != Code::Lea_r64_m
            || out.memory_base() != Register::RBP
            || out.memory_displacement64() != buffer
        {
            return Err(changed("prepare"));
        }
        let media = (media as u64).wrapping_sub(buffer) as usize;
        (PrepareAt::Direct(target), first, media)
    } else {
        // The media are read from the box the lookup returned, either directly
        // after an inline downcast (2498) or via a frame slot filled by an
        // outlined `Box::<dyn Any>::downcast::<PreparedMessage>` (2.0.100863).
        let boxed = code::last_write(body, post, base).ok_or(changed("prepare"))?;
        let (lookup_idx, lookup_target, type_id, type_id_slot) = if body[boxed].mnemonic()
            == Mnemonic::Mov
            && body[boxed].op1_kind() == OpKind::Register
            && body[boxed].op1_register() == Register::RAX
            && code::last_write(body, boxed, Register::RAX) == Some(first)
        {
            let between = &body[first + 1..post];
            let type_id = between
                .iter()
                .find(|instruction| {
                    instruction.code() == Code::Pcmpeqb_xmm_xmmm128
                        && instruction.is_ip_rel_memory_operand()
                })
                .and_then(|instruction| image.read(instruction.ip_rel_memory_address() as usize, 16))
                .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
                .ok_or(changed("prepared message type check"))?;
            let type_id_slot = between
                .iter()
                .find_map(|instruction| {
                    load(instruction)
                        .filter(|&(_, base, _)| base == Register::RDX)
                        .map(|(_, _, slot)| slot as usize)
                })
                .ok_or(changed("prepared message type check"))?;
            (first, target, type_id, type_id_slot)
        } else if let Some((_, Register::RBP, slot_plus_8)) = load(&body[boxed])
            && let Some(slot) = slot_plus_8.checked_sub(8)
        {
            // Find the outlined `Box::<dyn Any>::downcast::<PreparedMessage>`
            // call writing `Result<Box<PreparedMessage>, _>` into `[rbp + slot]`.
            // Skip other calls using the same frame slot (such as `drop` on the
            // `Err` path) by checking for the `pcmpeqb` `TypeId` comparison.
            let (downcast_idx, type_id, type_id_slot) = body[..boxed]
                .iter()
                .enumerate()
                .rev()
                .find_map(|(idx, ins)| {
                    let downcast_target = is_call(ins)?;
                    let writes_slot = code::last_write(body, idx, Register::RCX).is_some_and(|w| {
                        body[w].code() == Code::Lea_r64_m
                            && body[w].memory_base() == Register::RBP
                            && body[w].memory_displacement64() == slot
                    });
                    if !writes_slot {
                        return None;
                    }
                    let downcast_body = code::function(image, downcast_target)?;
                    let type_id = downcast_body
                        .iter()
                        .find(|instruction| {
                            instruction.code() == Code::Pcmpeqb_xmm_xmmm128
                                && instruction.is_ip_rel_memory_operand()
                        })
                        .and_then(|instruction| {
                            image.read(instruction.ip_rel_memory_address() as usize, 16)
                        })
                        .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())?;
                    let type_id_slot = downcast_body.iter().find_map(|instruction| {
                        load(instruction)
                            .filter(|&(_, base, _)| matches!(base, Register::R8 | Register::RDX))
                            .map(|(_, _, slot)| slot as usize)
                    })?;
                    Some((idx, type_id, type_id_slot))
                })
                .ok_or(changed("prepared message type check"))?;
            let lookup_idx = body[..downcast_idx]
                .iter()
                .rposition(|ins| is_call(ins).is_some())
                .ok_or(changed("prepared message lookup"))?;
            let lookup_target =
                is_call(&body[lookup_idx]).ok_or(changed("prepared message lookup"))?;
            (lookup_idx, lookup_target, type_id, type_id_slot)
        } else {
            return Err(changed("prepared message lookup"));
        };
        // The box is freed once its value is copied out.
        let free = if let Some((_, _, free)) = boxed_copy(body, copy) {
            Release::Allocation(free)
        } else {
            let free = body[copy + 1..]
                .iter()
                .find_map(is_call)
                .filter(|&free| {
                    at(image, free, Pattern::new("48 8B 09 BA"))
                        && image.read_u32(free + 4) == Some(size as u32)
                })
                .ok_or(changed("prepared message box"))?;
            Release::Box(free)
        };
        (
            PrepareAt::Boxed {
                lookup: lookup_target,
                type_id,
                type_id_slot,
                free,
            },
            lookup_idx,
            media,
        )
    };
    Ok((prepare, first, post, size, media))
}

/// The last stack argument stored between the context accessor and the
/// prepare call, the stamp: what a row context method returned, or a field
/// of the row context kept in the frame.
fn stamp(body: &[Instruction], accessor: usize, first: usize, frame: usize) -> Option<StampAt> {
    let (store, _) = body[accessor..first]
        .iter()
        .enumerate()
        .filter(|(_, instruction)| {
            instruction.code() == Code::Mov_rm64_r64
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSP
        })
        .max_by_key(|(_, instruction)| instruction.memory_displacement64())?;
    let store = accessor + store;
    let value = body[store].op1_register();
    let write = code::last_write(body, store, value)?;
    if let Some(method) = is_call(&body[write]) {
        return holds_row_context(body, write, Register::RCX, frame).then_some(StampAt::Call(method));
    }
    let (_, slot_base, slot) = load(&body[write]).filter(|&(_, base, _)| base == Register::RBP)?;
    // The first store to that slot, of a field loaded from the row context.
    let kept = body.iter().position(|instruction| {
        instruction.code() == Code::Mov_rm64_r64
            && instruction.memory_base() == slot_base
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == slot
    })?;
    let field = code::last_write(body, kept, body[kept].op1_register())?;
    let (_, context, offset) = load(&body[field])?;
    holds_row_context(body, field, context, frame).then_some(StampAt::Field(offset as usize))
}

/// Where the client context is in the app context (the eighth argument):
/// the row's first call after `__chkstk` is `lea rax, [rcx + offset]; ret`
/// on it.
fn client(image: &Image, body: &[Instruction], frame: usize) -> Option<usize> {
    let call = body.iter().enumerate().filter(|(_, instruction)| is_call(instruction).is_some()).nth(1)?.0;
    let target = is_call(&body[call])?;
    (at(image, target, Pattern::new("48 8D 41 ?? C3"))
        && holds_argument(body, call, Register::RCX, row_argument(frame, 7)))
    .then(|| image.read(target + 3, 1).map(|byte| byte[0] as usize))
    .flatten()
}

fn sets_size(op: &Instruction, reg: Register, size: usize) -> bool {
    op.code() == Code::Mov_r32_imm32 && op.op0_register() == reg && op.immediate(1) as usize == size
}

/// The memcpy variant of Arc::new copies T into an ArcInner on the
/// stack, allocates the aligned ArcInner, then copies it in full using
/// the same routine. Check both copies and the allocation, in order.
fn copies_arc(body: &[Instruction], size: usize) -> bool {
    let Some(alloc) = body.windows(3).position(|w| {
        sets_size(&w[0], Register::ECX, size + 16)
            && sets_size(&w[1], Register::EDX, 8)
            && is_call(&w[2]).is_some()
    }) else {
        return false;
    };
    let Some(copy) = body[..alloc].windows(2).find_map(|w| {
        sets_size(&w[0], Register::R8D, size).then_some(())?;
        is_call(&w[1])
    }) else {
        return false;
    };
    body[alloc + 3..].windows(3).any(|w| {
        sets_size(&w[0], Register::R8D, size + 16)
            && moves_pointer(&w[1], Register::RCX, Register::RAX)
            && is_call(&w[2]) == Some(copy)
    })
}

/// Whether `function` is `Arc::<T>::new` for a `T` of `size` bytes: a short
/// function copying `size` bytes and allocating `size + 0x10`.
fn arc_new_of(image: &Image, function: usize, size: usize) -> bool {
    let Some((start, end)) = image.function(function) else {
        return false;
    };
    if start != function || end - start >= 160 {
        return false;
    }
    let Some(body) = code::function(image, function) else {
        return false;
    };
    let moves = |reg, value| body.iter().any(|op| sets_size(op, reg, value));
    (moves(Register::ECX, size) && moves(Register::EDX, size + 0x10)) || copies_arc(&body, size)
}

/// 2.0.101652 emits two copies of the same PreparedMessage constructor.
/// Compare the decoded instructions with local jumps relative to the
/// function start. Calls and all external references must still agree.
fn same_constructor(left: &[Instruction], right: &[Instruction]) -> bool {
    let local = |body: &[Instruction], op: &Instruction| {
        let mut op = *op;
        if op.op0_kind() == OpKind::NearBranch64 && op.mnemonic() != Mnemonic::Call {
            let start = body[0].ip();
            if (start..body[body.len() - 1].next_ip()).contains(&op.near_branch64()) {
                op.set_near_branch64(op.near_branch64() - start);
            }
        }
        op
    };
    !left.is_empty() && left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| local(left, a) == local(right, b))
}

/// The message content builder: it loads [`DELETED_REPLY`] and its
/// `useMessageRenderedContent` toggle, itself (2208) or through a short
/// function returning it (2498). 2.0.101989 moved the deleted reply's text
/// two short calls down (a function of 125 bytes calls one of 255 that
/// loads it); that is looked for only where no candidate loads it itself.
/// Either way it is `fn(out, &Message, ...)`: 2.0.102223 also has it inlined
/// into the row that draws the example messages of the Accessibility
/// settings (`text_row.rs`), which is given that row instead.
pub(crate) fn find_content(anchors: &settings::Anchors) -> Site {
    let image = anchors.image;
    let anchor = crate::translation::CONTENT_ANCHOR;
    let loaders = anchors.functions_loading(anchor);
    let mut candidates = loaders.clone();
    for loader in loaders {
        if image.function(loader).is_some_and(|(start, end)| end - start < 0x80) {
            candidates.extend(
                image
                    .call_references(&[loader])
                    .into_iter()
                    .filter_map(|(_, site)| image.function(site).map(|(start, _)| start)),
            );
        }
    }
    let loading: Vec<usize> =
        candidates.iter().copied().filter(|&site| code::loads_text(image, site, DELETED_REPLY).is_some()).collect();
    if !loading.is_empty() {
        return unique(loading.into_iter().filter(|&site| takes_message(image, site)), "message content builder");
    }
    // A short function starting where it is called.
    let short = |function: usize| image.function(function).is_some_and(|(start, end)| start == function && end - start < 0x200);
    let loads_in = |function: usize| short(function) && code::loads_text(image, function, DELETED_REPLY).is_some();
    unique(
        candidates.into_iter().filter(|&site| {
            code::call_targets(image, site).is_some_and(|callees| {
                callees.into_iter().filter(|&callee| short(callee)).any(|callee| {
                    loads_in(callee) || code::call_targets(image, callee).is_some_and(|inner| inner.into_iter().any(loads_in))
                })
            }) && takes_message(image, site)
        }),
        "message content builder",
    )
}

/// Whether `function` reads the content of the message it is given second.
fn takes_message(image: &Image, function: usize) -> bool {
    code::function(image, function).is_some_and(|body| {
        let fields = code::argument_fields(&body, Register::RDX);
        [&LAYOUT_V1, &LAYOUT_V2].iter().any(|layout| fields.contains(&layout.content))
    })
}

/// In the message content builder, the call that gives the
/// `useMessageRenderedContent` toggle: the call after its load (2208), or
/// the call to the short function that loads it (2498).
pub(crate) fn content_toggle(image: &Image, content: usize) -> Option<usize> {
    let anchor = crate::translation::CONTENT_ANCHOR;
    let calls = code::calls(&code::function(image, content)?);
    if let Some(load) = code::loads_text(image, content, anchor) {
        return calls.iter().find(|call| call.at > load).map(|call| call.at);
    }
    calls
        .iter()
        .find(|call| {
            image.function(call.target).is_some_and(|(start, end)| {
                start == call.target && end - start < 0x80 && code::loads_text(image, start, anchor).is_some()
            })
        })
        .map(|call| call.at)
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
    (read.contains(&LAYOUT_V1.message_id) && read.contains(&LAYOUT_V1.channel_id))
        || (read.contains(&LAYOUT_V2.message_id) && read.contains(&LAYOUT_V2.channel_id))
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

pub(crate) fn find(anchors: &settings::Anchors, row: Site, content: Site) -> Found {
    let image = anchors.image;

    // 1. Locate `serde_json` Message wrapper via `MESSAGE_FIELDS_ANCHOR` + `mov r8d, 0x2a0|0x2b0`.
    let deser_inner = unique(
        anchors
            .functions_loading(MESSAGE_FIELDS_ANCHOR)
            .into_iter()
            .filter(|&site| has(image, site, SIZE_2A0) || has(image, site, SIZE_2B0)),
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

    // 4. Inside `row`, `Message::clone` is the unique long callee that reads a message.
    let row_info = row.as_ref().map_err(Clone::clone).and_then(|&row_fn| {
        self::row_with_layout(image, row_fn).map(|(body, frame, layout)| (row_fn, body, frame, layout))
    });
    let clone_message = row_info.as_ref().map_err(Clone::clone).and_then(|(row_fn, _, _, layout)| {
        let callees = code::call_targets(image, *row_fn).unwrap_or_default();
        unique(callees.into_iter().filter(|&target| clones_message(image, target, layout)), "Message::clone")
    });

    // 5. Callers of `Message::clone` call `Arc::<Message>::new` (< 160 bytes, copies sizeof(Message) & allocs +0x10).
    let arc_message_new = match (&row_info, &clone_message) {
        (Ok((_, _, _, layout)), Ok(clone_fn)) => {
            let callers: Vec<usize> = image
                .call_references(&[*clone_fn])
                .into_iter()
                .filter_map(|(_, site)| image.function(site).map(|(s, _)| s))
                .collect();
            let mut found = Err("Arc::<Message>::new was not found".into());
            'outer: for caller in callers {
                for callee in code::call_targets(image, caller).unwrap_or_default() {
                    if let Some((s, e)) = image.function(callee)
                        && s == callee
                        && e - s < 160
                        && has_arc_message_new(image, callee, layout)
                    {
                        found = Ok(callee);
                        break 'outer;
                    }
                }
            }
            found
        }
        (Err(e), _) | (_, Err(e)) => Err(e.clone()),
    };

    // 6. `Arc::<PreparedMessage>::new`, for the size the row copies, is
    // called by a caller of the content builder, which prepares messages.
    let arc_prepared_new = row_info.as_ref().map_err(Clone::clone).and_then(|(_, body, frame, _)| {
        let size = prepared(image, body, *frame)?.size;
        let content = content.clone()?;
        let mut candidates: Vec<_> = image
            .call_references(&[content])
            .into_iter()
            .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
            .flat_map(|caller| code::call_targets(image, caller).unwrap_or_default())
            .filter(|&callee| arc_new_of(image, callee, size))
            .collect();
        candidates.sort_unstable();
        candidates.dedup();
        if let [a, b] = candidates.as_slice()
            && let Some(left) = code::function(image, *a)
            && let Some(right) = code::function(image, *b)
            && copies_arc(&left, size)
            && same_constructor(&left, &right)
        {
            return Ok(*a);
        }
        unique(candidates, "Arc::<PreparedMessage>::new")
    });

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
    let (body, frame, layout, row_field) = self::row_parts(image, row)?;
    let equal = equality(image, &body)?;
    passes_on(image, row, "message row renderer", ROW_ARGUMENTS)?;
    passes_on(image, equal, "message row comparison", EQUAL_ARGUMENTS)?;
    let ops = if need_projection {
        let p = parse_message.clone()?;
        let d = drop_message.clone()?;
        let c = clone_message.clone()?;
        let a = arc_message_new.clone()?;
        let ap = arc_prepared_new.clone()?;
        let prepared = prepared(image, &body, frame)?;
        let starts = |address: usize| image.function(address).is_some_and(|(s, _)| s == address);
        // Leaf functions (the accessors, the box's free) have no unwind
        // entry to start; they are direct call targets in the code.
        let code = |address: usize| image.is_code(address);
        let prepare_starts = match prepared.prepare {
            PrepareAt::Direct(prepare) => starts(prepare),
            PrepareAt::Boxed { lookup, free: Release::Box(free), .. } => starts(lookup) && code(free),
            PrepareAt::Boxed { lookup, free: Release::Allocation(free), type_id_slot, .. } => {
                // The new copy and release sequence belongs to the V2
                // row with a relocated Arc (2.0.101652 and 2.0.101989).
                // Check it on warm starts too.
                layout.is_v2
                    && matches!(row_field, ROW_MESSAGE_101652 | ROW_MESSAGE_101989)
                    && starts(lookup)
                    && code(free)
                    && type_id_slot == 24
                    && protoncord_hook::arguments::arguments(image, lookup) == Some(LOOKUP_ARGUMENTS)
                    && protoncord_hook::arguments::arguments(image, free).is_some_and(|args| args <= 3)
            }
        };
        // Phoenix's functions are called with the arguments their types
        // declare: one taking more would read whatever is left there.
        let (direct, lookup) = match prepared.prepare {
            PrepareAt::Direct(prepare) => (Some(prepare), None),
            PrepareAt::Boxed { lookup, .. } => (None, Some(lookup)),
        };
        let stamp = match prepared.stamp {
            StampAt::Call(method) => Some(method),
            StampAt::Field(_) => None,
        };
        for (name, function, given) in [
            ("message parser", Some(p), <ParseMessageFn as Function>::ARGUMENTS),
            ("message drop", Some(d), <DropMessageFn as Function>::ARGUMENTS),
            ("message clone", Some(c), <CloneMessageFn as Function>::ARGUMENTS),
            ("Arc::<Message>::new", Some(a), <ArcNewFn as Function>::ARGUMENTS),
            ("Arc::<PreparedMessage>::new", Some(ap), <ArcNewFn as Function>::ARGUMENTS),
            ("prepared media handler", Some(prepared.post), <PostPrepareMediaFn as Function>::ARGUMENTS),
            ("message preparer", direct, <PrepareMessageFn as Function>::ARGUMENTS),
            ("prepared message lookup", lookup, LOOKUP_ARGUMENTS),
            ("prepare context accessor", Some(prepared.context), <ContextFn as Function>::ARGUMENTS),
            ("prepare stamp method", stamp, <StampFn as Function>::ARGUMENTS),
        ] {
            if let Some(function) = function
                && let Some(takes) = protoncord_hook::arguments::arguments(image, function)
                && takes > given
            {
                return Err(format!("the {name} takes {takes} arguments, projection gives it {given}"));
            }
        }
        if image.function(p).is_none_or(|(s, e)| s != p || e - s >= 100)
            || image.function(d).is_none_or(|(s, e)| s != d || e - s <= 1800)
            || !clones_message(image, c, layout)
            || !has_arc_message_new(image, a, layout)
            || !arc_new_of(image, ap, prepared.size)
            || !prepare_starts
            || !starts(prepared.post)
            || !code(prepared.context)
            || matches!(prepared.stamp, StampAt::Call(method) if !code(method))
            || prepared.media + 16 > prepared.size
            || prepared.theme > 0x400
        {
            return Err("message projection helper ABI changed".into());
        }
        Some(OpsAddrs {
            parse_message: p,
            drop_message: d,
            clone_message: c,
            arc_message_new: a,
            arc_prepared_new: ap,
            prepared,
        })
    } else {
        None
    };
    let viewer = need_projection.then(|| {
        let site = viewer.clone()?;
        if !viewer_at(image, site) {
            return Err("media viewer content builder changed".to_owned());
        }
        passes_on(image, site, "media viewer content builder", VIEWER_ARGUMENTS)?;
        Ok(site)
    });
    Ok(Plan {
        row,
        equal,
        layout,
        row_field,
        ops,
        viewer,
    })
}

/// How many arguments each detour passes on: as many as its type has.
const ROW_ARGUMENTS: usize = <RowFn as Function>::ARGUMENTS;
const EQUAL_ARGUMENTS: usize = <EqualFn as Function>::ARGUMENTS;
const VIEWER_ARGUMENTS: usize = <ViewerFn as Function>::ARGUMENTS;

/// A hook is refused when its target takes more arguments than its detour
/// passes on. Say so when planning, where the offline checks see it, not
/// first when Phoenix starts.
fn passes_on(image: &Image, function: usize, name: &str, passes: usize) -> Result<(), String> {
    match protoncord_hook::arguments::arguments(image, function) {
        Some(takes) if takes > passes => Err(format!("the {name} takes {takes} arguments, its detour passes on {passes}")),
        _ => Ok(()),
    }
}

/// Hooks `row` and `equal` once for both message projection and translation.
///
/// # Safety
/// Must be called before Phoenix's entry point while no thread runs these functions.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    set_message_layout(plan.layout.is_v2);
    // Rows are looked in this field first, so a build is never read by
    // another build's layout. The others stay as a checked fallback.
    ROW_MESSAGE_FIELD.store(plan.row_field, Ordering::Relaxed);
    let (row_orig, equal_orig) = unsafe {
        let row = protoncord_hook::hook(image, plan.row, Detour::of(row_detour as RowFn))?;
        let equal = protoncord_hook::hook::hook_with_scratch_rax(
            image,
            plan.equal,
            Detour::of(equal_detour as EqualFn),
        )?;
        (
            std::mem::transmute::<usize, RowFn>(row),
            std::mem::transmute::<usize, EqualFn>(equal),
        )
    };
    // SAFETY: `plan` checked that each address starts the function it is
    // called as.
    let ops = plan.ops.map(|a| unsafe {
        let prepared = a.prepared;
        MessageOps {
            parse: std::mem::transmute::<usize, ParseMessageFn>(a.parse_message),
            clone: std::mem::transmute::<usize, CloneMessageFn>(a.clone_message),
            drop: std::mem::transmute::<usize, DropMessageFn>(a.drop_message),
            arc_new: std::mem::transmute::<usize, ArcNewFn>(a.arc_message_new),
            prepare: match prepared.prepare {
                PrepareAt::Direct(prepare) => {
                    Prepare::Direct(std::mem::transmute::<usize, PrepareMessageFn>(prepare))
                }
                PrepareAt::Boxed {
                    lookup,
                    type_id,
                    type_id_slot,
                    free,
                } => Prepare::Boxed {
                    lookup,
                    type_id,
                    type_id_slot,
                    free: match free {
                        Release::Box(f) => Release::Box(std::mem::transmute::<usize, FreeBoxFn>(f)),
                        Release::Allocation(f) => Release::Allocation(std::mem::transmute::<usize, DeallocFn>(f)),
                    },
                },
            },
            post_prepare: std::mem::transmute::<usize, PostPrepareMediaFn>(prepared.post),
            arc_prepared_new: std::mem::transmute::<usize, ArcNewFn>(a.arc_prepared_new),
            context: std::mem::transmute::<usize, ContextFn>(prepared.context),
            theme: prepared.theme,
            stamp: match prepared.stamp {
                StampAt::Field(offset) => Stamp::Field(offset),
                StampAt::Call(method) => Stamp::Call(std::mem::transmute::<usize, StampFn>(method)),
            },
            client: prepared.client,
            prepared_size: prepared.size,
            media: prepared.media,
        }
    });
    HOOKS
        .set(Hooks {
            row_orig,
            equal_orig,
            ops,
        })
        .map_err(|_| "message row hook installed twice".to_owned())?;
    if ops.is_some() {
        PROJECTION_ACTIVE.store(true, Ordering::Release);
    }
    if let Some(viewer) = plan.viewer {
        let installed = viewer.and_then(|site| {
            // SAFETY: as for the row hook, nothing runs this function yet,
            // and `viewer_at` checked the function the trampoline continues.
            let orig = unsafe {
                let orig = protoncord_hook::hook(image, site, Detour::of(viewer_detour as ViewerFn))?;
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
/// `{ "text": "...", "attachments": [...], "row_only": bool, "replace_attachments": bool }`.
pub(crate) type ProjectHandler =
    Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;

struct RegisteredProjector {
    generation: u64,
    /// The plugin's ID, which its UI events are sent by.
    plugin: String,
    project: ProjectHandler,
    preview: Option<preview::Preview>,
}

static PROJECTOR: RwLock<Option<RegisteredProjector>> = RwLock::new(None);

/// Whether the host can display verified message content in chat rows.
pub(crate) fn available() -> bool {
    PROJECTION_ACTIVE.load(Ordering::Acquire)
}

/// Why a projector was not registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The plugin asking is being stopped.
    Stopping,
    /// Another plugin holds the projector.
    Taken,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stopping => "plugin is stopping",
            Self::Taken => "another plugin already projects encrypted messages",
        })
    }
}

pub(crate) fn set_projector(
    generation: u64,
    plugin: &str,
    active: impl FnOnce() -> bool,
    project: ProjectHandler,
) -> Result<(), Refused> {
    let mut slot = PROJECTOR.write().unwrap_or_else(PoisonError::into_inner);
    if !active() {
        return Err(Refused::Stopping);
    }
    if slot
        .as_ref()
        .is_some_and(|current| current.generation != generation)
    {
        return Err(Refused::Taken);
    }
    *slot = Some(RegisteredProjector {
        generation,
        plugin: plugin.to_owned(),
        project,
        preview: None,
    });
    drop(slot);
    // Clear any prior Skip entries so newly loaded plugin projects visible rows.
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.entries.clear();
    cache.rebuild_once.clear();
    cache.stale.clear();
    cache.refreshing.clear();
    drop(cache);
    window::refresh();
    Ok(())
}

pub(crate) fn revoke_generation(generation: u64) {
    let mut slot = PROJECTOR.write().unwrap_or_else(PoisonError::into_inner);
    let projector = slot.as_ref().is_some_and(|current| current.generation == generation);
    if projector {
        *slot = None;
    }
    drop(slot);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if projector {
        // Its queued jobs never answer: a row that waited for one would
        // never be asked about by the next projector.
        cache.stale.clear();
        cache.refreshing.clear();
    }
    let rebuild = cache.revoke(generation);
    drop(cache);
    crate::replies::forget();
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
    cache.stale.clear();
    cache.refreshing.clear();
    // The rows are drawn as their envelopes until they are projected again,
    // so nothing a projection added to them stays.
    *ROW_EXTRAS.lock().unwrap_or_else(PoisonError::into_inner) = Default::default();
    ANY_ROW_MENUS.store(false, Ordering::Release);
    ANY_ROW_TONES.store(false, Ordering::Release);
    READY.notify_all();
    crate::replies::forget();
    // The files' URLs stop working now; erasing their bytes, which can take
    // a while, waits until the UI thread can draw again.
    let retired = media::take_decrypted();
    unfurl::clear_cache();
    drop(cache);
    window::refresh();
    drop(retired);
}

/// Phoenix's window now shows `account`: rows that could not be opened try
/// again at once, since it may open them, and rows that were another
/// account's view become its own. Each keeps what it shows until then.
pub(crate) fn account_shown(account: u64) {
    let changed = CACHE.lock().unwrap_or_else(PoisonError::into_inner).account_shown(account);
    if changed {
        window::refresh();
    }
}

/// Tells the session whose window the row `this` is drawn in, while several
/// accounts are signed in: `app_cx` holds that account's client. Only rows
/// of the conversation in the chat pane count, not those of a search or of
/// pinned messages.
///
/// # Safety
/// `this` is the row Phoenix's renderer was given.
unsafe fn note_window(this: Ptr, app_cx: usize, ops: MessageOps) {
    let Some(shown) = crate::chat::shown() else { return };
    let Some(client) = app_cx
        .checked_add(ops.client)
        .filter(|_| app_cx >= 0x10000)
        .and_then(protoncord_hook::memory::read_usize)
    else {
        return;
    };
    let Some(message) = row_message(this) else { return };
    // SAFETY: `row_message` checked the whole message is readable.
    let channel = unsafe { message.add(message_layout().channel_id).cast::<u64>().read() };
    if channel == shown {
        crate::session::drawn(client, channel);
    }
}

/// Projects `message` of `channel` again, as its plugin asked: a row that
/// shows a projection keeps it until the new one is ready, so it never
/// flashes its envelope; one that failed tries again.
pub(crate) fn reproject(channel: u64, message: u64) {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let keys: Vec<(Key, bool)> = cache
        .entries
        .iter()
        .filter(|(key, _)| key.channel == channel && key.message == message)
        .map(|(key, entry)| (*key, matches!(entry, Entry::Skip { .. })))
        .collect();
    if keys.is_empty() {
        return;
    }
    for (key, failed) in keys {
        if failed {
            cache.entries.remove(&key);
        } else {
            // A pending row is marked too: its projection may have been
            // made before what the plugin now has.
            cache.stale.insert(key);
        }
    }
    cache.rebuild_once.insert(message);
    drop(cache);
    window::refresh();
}

/// Redraw an already projected message after a local reaction. Preserve the
/// current viewer and media until the row next draws using the updated source.
pub(crate) fn reaction_changed(channel: u64, message: u64) {
    let changed = CACHE.lock().unwrap_or_else(PoisonError::into_inner).mark_reaction(channel, message);
    if changed {
        window::refresh();
    }
}

/// Drops the cached projections of `messages`, whose decrypted files were
/// evicted from `media::CACHE`, and any projection of them still running:
/// their URLs answer 404 and would leave grey boxes when the user scrolls
/// back.
pub(crate) fn evict_messages(messages: &HashSet<u64>) {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).evict(messages);
    READY.notify_all();
}

/// Puts the previews now fetched for `links` on the rows of `message` that
/// still show those links. Their plugin is not asked again: projecting a row
/// of encrypted files once more would download and open them again.
fn add_previews(channel: u64, message: u64, links: &[String]) {
    let Some(embeds) = unfurl::cached_embeds(links).filter(|embeds| !embeds.is_empty()) else {
        return;
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let (added, ask) = cache.add_embeds(channel, message, links, &embeds);
    drop(cache);
    if ask {
        reproject(channel, message);
    } else if added {
        window::refresh();
    }
}

// ---------------------------------------------------------------------------
// Projection cache & worker pools

/// A row's envelope. It names no account: the plugin opens a row with
/// whichever account signed in here the message was sealed for, so what a
/// message says projects the same whichever account Phoenix shows. A
/// projection that is one account's view (a key it trusts and another does
/// not) says whose, and is made again for the other (`account_shown`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    channel: u64,
    message: u64,
    author: u64,
    digest: [u8; 32],
}

struct ReadyPayload {
    generation: u64,
    /// The account the row was projected for, if another's would differ.
    account: Option<u64>,
    json: zeroize::Zeroizing<String>,
    /// `json` without its embeds, when it has any.
    without_embeds: Option<zeroize::Zeroizing<String>>,
    replace_attachments: bool,
    replace_embeds: bool,
    replace_stickers: bool,
    flags: u32,
    /// The links in the row's text whose previews it shows, or will.
    links: Vec<String>,
}

impl ReadyPayload {
    /// The same row with `embeds`, once its links' previews are there. None
    /// if it already has some.
    fn with_embeds(&self, embeds: &[Value]) -> Option<Self> {
        if self.replace_embeds {
            return None;
        }
        let mut message: Value = serde_json::from_str(&self.json).ok()?;
        message.as_object_mut()?.insert("embeds".into(), Value::Array(embeds.to_vec()));
        Some(Self {
            json: zeroize::Zeroizing::new(message.to_string()),
            without_embeds: Some(self.json.clone()),
            replace_embeds: true,
            ..self.copy()
        })
    }

    /// The same payload in a buffer of its own, erased when dropped, to
    /// build a row from while the cache is unlocked.
    fn copy(&self) -> Self {
        Self {
            generation: self.generation,
            account: self.account,
            json: zeroize::Zeroizing::new(self.json.as_str().to_owned()),
            without_embeds: self.without_embeds.as_deref().map(|json| zeroize::Zeroizing::new(json.to_owned())),
            replace_attachments: self.replace_attachments,
            replace_embeds: self.replace_embeds,
            replace_stickers: self.replace_stickers,
            flags: self.flags,
            links: self.links.clone(),
        }
    }
}

/// The most rows one projection keeps built from different native messages.
const MOST_BUILT: usize = 3;
/// How long a row built from a message other than the newest one is kept
/// while no row draws it. A message Phoenix replaced is not drawn again; a
/// copy another view holds goes on being drawn.
const BUILT_KEPT: Duration = Duration::from_secs(2);

/// A projected row built from one native message. A reaction changes that
/// message, or Phoenix replaces it, without changing its envelope.
#[derive(Debug)]
struct Built {
    /// The address of the native message's `Arc`: an identity only, never
    /// dereferenced. Zero once a reaction of ours changed the message.
    source: usize,
    /// A weak reference on that message while the row is kept, so no later
    /// message is given its address and mistaken for it.
    pin: Option<Source>,
    arc_msg: usize,
    arc_prep: usize,
    /// When a row last drew it.
    drawn: Instant,
}

enum Entry {
    Pending { generation: u64, ticket: u64 },
    Skip { generation: u64, until: Instant },
    /// Phoenix's markdown hook already draws this text-only message exactly
    /// as projected, so the row renders unchanged.
    Native { generation: u64 },
    ReadyJson(ReadyPayload),
    Ready {
        payload: ReadyPayload,
        /// Never empty; the newest last. Each draws `payload` with the
        /// reactions of the message it was built from.
        built: Vec<Built>,
    },
}

impl Entry {
    /// The account the row was projected for, if another's would differ.
    fn made_for(&self) -> Option<u64> {
        match self {
            Self::ReadyJson(payload) | Self::Ready { payload, .. } => payload.account,
            _ => None,
        }
    }

    fn owner(&self) -> u64 {
        match *self {
            Self::Pending { generation, .. }
            | Self::Skip { generation, .. }
            | Self::Native { generation } => generation,
            Self::ReadyJson(ref p) | Self::Ready { payload: ref p, .. } => p.generation,
        }
    }
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    rebuild_once: HashSet<u64>,
    /// Rows a plugin asked to project again (`reproject`). Each keeps what
    /// it shows until its next projection is ready.
    stale: HashSet<Key>,
    /// The ticket of the projection running again for each row.
    refreshing: HashMap<Key, u64>,
    /// The account Phoenix's window shows, once several are signed in.
    viewer: Option<u64>,
    /// When each entry was last inserted or drawn, by `clock`.
    used: HashMap<Key, u64>,
    clock: u64,
}

impl Cache {
    /// Phoenix's window shows `account`: rows that failed are asked about
    /// again, and those projected for another account are projected again
    /// for this one. Whether there were any.
    fn account_shown(&mut self, account: u64) -> bool {
        self.viewer = Some(account);
        let Self { entries, stale, .. } = self;
        let before = entries.len();
        entries.retain(|_, entry| !matches!(entry, Entry::Skip { .. }));
        let mut changed = entries.len() != before;
        for (key, _) in entries.iter().filter(|(_, entry)| entry.made_for().is_some_and(|made| made != account)) {
            stale.insert(*key);
            changed = true;
        }
        changed
    }

    /// A row's first projection was made for `made`, while Phoenix may have
    /// gone on to show another account: it is then made again.
    fn projected_for(&mut self, key: Key, made: Option<u64>) {
        if made.is_some() && self.viewer.is_some() && made != self.viewer {
            self.stale.insert(key);
        }
    }

    /// Forgets the rows of projector `generation`: whether there were any.
    fn revoke(&mut self, generation: u64) -> bool {
        let Self { entries, rebuild_once, .. } = self;
        let before = entries.len();
        entries.retain(|key, entry| {
            let gone = entry.owner() == generation;
            if gone {
                rebuild_once.insert(key.message);
            }
            !gone
        });
        entries.len() != before
    }

    /// Forgets everything about `messages`, whose files are gone.
    fn evict(&mut self, messages: &HashSet<u64>) {
        let Self { entries, rebuild_once, .. } = self;
        entries.retain(|key, _| {
            let gone = messages.contains(&key.message);
            if gone {
                rebuild_once.insert(key.message);
            }
            !gone
        });
        self.stale.retain(|key| !messages.contains(&key.message));
        self.refreshing.retain(|key, _| !messages.contains(&key.message));
        self.used.retain(|key, _| !messages.contains(&key.message));
    }

    /// Adds `embeds`, the previews of `links`, to `message`'s rows that show
    /// those links: whether any row has them now, and whether one's plugin
    /// must project it again to show them.
    fn add_embeds(&mut self, channel: u64, message: u64, links: &[String], embeds: &[Value]) -> (bool, bool) {
        let (mut added, mut ask) = (false, false);
        for (_, entry) in self.entries.iter_mut().filter(|(key, _)| key.channel == channel && key.message == message) {
            let next = match entry {
                Entry::ReadyJson(payload) | Entry::Ready { payload, .. } if payload.links == links => {
                    payload.with_embeds(embeds)
                }
                // A row built this moment has its projection taken out.
                Entry::Native { .. } | Entry::Pending { .. } => {
                    ask = true;
                    None
                }
                _ => None,
            };
            if let Some(next) = next {
                *entry = Entry::ReadyJson(next);
                added = true;
            }
        }
        if added {
            self.rebuild_once.insert(message);
        }
        (added, ask)
    }

    /// Rows built for `message` are built again when next drawn: a zero
    /// source never matches a live message, so this holds when Phoenix
    /// changes the message in place. Whether any row was marked: changes
    /// before the next frame need just one rebuild.
    fn mark_reaction(&mut self, channel: u64, message: u64) -> bool {
        let mut marked = false;
        for (_, entry) in self.entries.iter_mut().filter(|(key, _)| key.channel == channel && key.message == message) {
            if let Entry::Ready { built, .. } = entry {
                for row in built {
                    marked |= std::mem::replace(&mut row.source, 0) != 0;
                    row.pin = None;
                }
            }
        }
        marked
    }

    /// The row built from the native message at `source` for projection
    /// `generation`, if it may be drawn: the newest one, or another a row
    /// drew a moment ago. None when the row is built again from `source`,
    /// with the same payload: the plugin is not asked again.
    fn built(&mut self, key: Key, generation: u64, source: usize, now: Instant) -> Option<(usize, usize)> {
        let Some(Entry::Ready { payload, built }) = self.entries.get_mut(&key) else {
            return None;
        };
        if payload.generation != generation || source == 0 {
            return None;
        }
        let newest = built.len().checked_sub(1)?;
        let (index, row) = built.iter_mut().enumerate().find(|(_, row)| row.source == source)?;
        if index != newest && now.saturating_duration_since(row.drawn) > BUILT_KEPT {
            return None;
        }
        row.drawn = now;
        Some((row.arc_msg, row.arc_prep))
    }

    /// Keeps `row`, built from the payload whose text is at `json`, as the
    /// newest of `key`'s rows. False if a new projection replaced that
    /// payload meanwhile. Rows marked or not drawn for a while are dropped.
    fn add_built(&mut self, key: Key, generation: u64, json: *const u8, row: Built) -> bool {
        let Some(Entry::Ready { payload, built }) = self.entries.get_mut(&key) else {
            return false;
        };
        if payload.generation != generation || payload.json.as_ptr() != json {
            return false;
        }
        built.retain(|old| {
            old.source != 0 && old.source != row.source && row.drawn.saturating_duration_since(old.drawn) <= BUILT_KEPT
        });
        built.push(row);
        while built.len() > MOST_BUILT {
            built.remove(0);
        }
        true
    }

    /// The rebuilt message and prepared message of the newest row of `key`'s
    /// projection `generation`.
    fn newest(&self, key: Key, generation: u64) -> Option<(usize, usize)> {
        match self.entries.get(&key) {
            Some(Entry::Ready { payload, built }) if payload.generation == generation => {
                built.last().map(|row| (row.arc_msg, row.arc_prep))
            }
            _ => None,
        }
    }

    // Each job owns exactly one pending slot. An invalidation can remove and
    // requeue the same row while the previous callback is still running.
    fn begin(&mut self, key: Key, generation: u64) -> u64 {
        // Keep only one version per Discord record. Revisiting older bytes
        // after an edit must consult the plugin's current replay decisions.
        if !self.entries.contains_key(&key) {
            self.entries.retain(|old, _| old.message != key.message);
            self.refreshing.retain(|old, _| old.message != key.message || *old == key);
            // A row whose files were ready before its first drawing was
            // finished is still asked about again.
            self.stale.retain(|old| old.message != key.message || *old == key);
        }
        let ticket = self.clock;
        self.insert(key, Entry::Pending { generation, ticket });
        ticket
    }

    fn pending(&self, key: Key, ticket: u64) -> bool {
        matches!(self.entries.get(&key), Some(Entry::Pending { ticket: current, .. }) if *current == ticket)
    }

    /// A file refresh can finish while the UI thread builds this row. Only
    /// the same live projection can replace it.
    fn refreshed(&self, key: Key, generation: u64) -> bool {
        matches!(self.entries.get(&key), Some(Entry::ReadyJson(payload)) if payload.generation == generation)
    }

    /// Whether job `ticket` for `key` still counts: the row's pending
    /// projection, or the one running again for a row that shows one.
    fn live(&self, key: Key, ticket: u64, refresh: bool) -> bool {
        if refresh {
            self.refreshing.get(&key) == Some(&ticket)
        } else {
            self.pending(key, ticket)
        }
    }

    /// Starts the projection again for a row a plugin asked about, if it
    /// did. The row goes on showing what it shows meanwhile.
    fn refresh_if_stale(&mut self, key: Key, generation: u64, envelope: &[u8]) {
        // One at a time: a second projection would take the place of the
        // first and lose the opened files it came back with.
        if self.refreshing.contains_key(&key) || !self.stale.remove(&key) {
            return;
        }
        let Ok(envelope) = std::str::from_utf8(envelope) else {
            return;
        };
        self.clock += 1;
        let ticket = self.clock;
        self.refreshing.insert(key, ticket);
        enqueue(Job {
            generation,
            key,
            ticket,
            envelope: envelope.to_owned(),
            retry: false,
            refresh: true,
        });
    }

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
/// Signalled whenever a pending projection finishes, for a row waiting on it.
static READY: Condvar = Condvar::new();

struct Job {
    generation: u64,
    key: Key,
    ticket: u64,
    envelope: String,
    /// The projector already failed on this message and is being asked again.
    retry: bool,
    /// The row shows a projection and a plugin asked for a new one.
    refresh: bool,
}

/// Opening a message's text takes about a millisecond and its files are
/// opened by the plugin apart from the projection, so a few workers keep a
/// conversation full of encrypted rows from waiting on each other.
const PROJECT_WORKERS: usize = 4;

static WORKER_TX: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();

fn enqueue(job: Job) {
    let tx = WORKER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        for idx in 0..PROJECT_WORKERS {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("protoncord-project-{idx}"))
                .stack_size(256 * 1024)
                .spawn(move || worker_loop(rx));
        }
        Mutex::new(tx)
    });
    if let Ok(sender) = tx.lock() {
        let _ = sender.send(job);
    }
}

/// An item a projection adds to its row's message menu.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct RowItem {
    id: String,
    label: String,
}

impl RowItem {
    /// As a plugin's own menu items must be: an ID of 1 to 64 printable
    /// ASCII characters and a one-line label of 1 to 64 characters.
    fn valid(&self) -> bool {
        (1..=64).contains(&self.id.len())
            && self.id.bytes().all(|byte| byte.is_ascii_graphic())
            && (1..=crate::menus::MAX_LABEL).contains(&self.label.trim().chars().count())
            && !self.label.chars().any(char::is_control)
    }
}

/// How a projected row is set apart: a tint behind it and a bar down its
/// left side, in the theme's colour for what the row is.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Tone {
    /// What the plugin vouches for, such as an opened encrypted message.
    Secure,
    /// Something the user should look at.
    Warning,
    /// Something wrong.
    Danger,
}

impl Tone {
    /// The theme token the bar is drawn in, and its colour where the theme
    /// has none.
    fn token(self) -> (&'static str, u32) {
        match self {
            Self::Secure => ("status-positive", 0x23a5_5aff),
            Self::Warning => ("status-warning", 0xf0b2_32ff),
            Self::Danger => ("status-danger", 0xda37_3cff),
        }
    }

    /// The bar's colour and the tint's, `0xRRGGBBAA`: the tint is the bar's
    /// colour at 7%.
    fn colours(self) -> (u32, u32) {
        let (token, fallback) = self.token();
        let bar = settings::colour(token).unwrap_or(fallback) | 0xff;
        (bar, (bar & !0xff) | 0x12)
    }
}

/// What a projected row adds to how it is drawn.
#[derive(Default)]
struct RowExtras {
    items: Vec<RowItem>,
    tone: Option<Tone>,
}

/// The most items one row adds to its menu.
const MOST_ROW_ITEMS: usize = 4;
/// The most rows whose extras are kept.
const MOST_ROW_EXTRAS: usize = 2048;

/// Each projected row's extras, by channel and message, with the projector
/// generation that gave them, and the rows in the order they came.
type KeptExtras = (HashMap<(u64, u64), (u64, RowExtras)>, VecDeque<(u64, u64)>);
static ROW_EXTRAS: LazyLock<Mutex<KeptExtras>> = LazyLock::new(Default::default);
/// Whether any row has items, so a menu no row adds to costs nothing.
static ANY_ROW_MENUS: AtomicBool = AtomicBool::new(false);
/// Whether any row has a tone, so drawing rows costs nothing until one does.
static ANY_ROW_TONES: AtomicBool = AtomicBool::new(false);

fn set_row_extras(channel: u64, message: u64, generation: u64, extras: RowExtras) {
    let mut kept = ROW_EXTRAS.lock().unwrap_or_else(PoisonError::into_inner);
    let (rows, order) = &mut *kept;
    if extras.items.is_empty() && extras.tone.is_none() {
        if rows.remove(&(channel, message)).is_some() {
            order.retain(|key| *key != (channel, message));
        }
    } else {
        if rows.insert((channel, message), (generation, extras)).is_none() {
            order.push_back((channel, message));
        }
        while rows.len() > MOST_ROW_EXTRAS {
            let Some(oldest) = order.pop_front() else { break };
            rows.remove(&oldest);
        }
    }
    if rows.is_empty() {
        ANY_ROW_MENUS.store(false, Ordering::Release);
        ANY_ROW_TONES.store(false, Ordering::Release);
    } else {
        ANY_ROW_MENUS.store(rows.values().any(|(_, extras)| !extras.items.is_empty()), Ordering::Release);
        ANY_ROW_TONES.store(rows.values().any(|(_, extras)| extras.tone.is_some()), Ordering::Release);
    }
}

/// What message `message` of `channel` added to its row, read with `read`,
/// if the projector that gave it is still the one.
fn with_row_extras<T>(channel: u64, message: u64, read: impl FnOnce(&RowExtras) -> T) -> Option<T> {
    let generation = PROJECTOR.read().unwrap_or_else(PoisonError::into_inner).as_ref()?.generation;
    let kept = ROW_EXTRAS.lock().unwrap_or_else(PoisonError::into_inner);
    let (owner, extras) = kept.0.get(&(channel, message))?;
    (*owner == generation).then(|| read(extras))
}

/// Whether some projected row adds items to its message menu.
pub(crate) fn has_row_items() -> bool {
    ANY_ROW_MENUS.load(Ordering::Acquire)
}

/// The items message `message` of `channel` adds to its menu: each one's
/// ID and label.
pub(crate) fn row_items(channel: u64, message: u64) -> Vec<(String, String)> {
    with_row_extras(channel, message, |extras| {
        extras.items.iter().map(|item| (item.id.clone(), item.label.trim().to_owned())).collect()
    })
    .unwrap_or_default()
}

/// The tone the row of message `message` in `channel` is drawn with.
fn row_tone(channel: u64, message: u64) -> Option<Tone> {
    if !ANY_ROW_TONES.load(Ordering::Acquire) {
        return None;
    }
    with_row_extras(channel, message, |extras| extras.tone).flatten()
}

thread_local! {
    /// The channel and message of the envelope row `prepare_row` was last
    /// given, on this (Phoenix's UI) thread.
    static ROW_KEY: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

/// Draws the row of message `message` in `channel`, which the row renderer
/// wrote into `out`, in its tone, if its projection has one: its element in
/// a box tinted the tone's colour, with a bar of it down the left side. Rows
/// next to each other join into one band.
///
/// # Safety
/// `out` is the `AnyElement` the row renderer wrote.
unsafe fn band_row(channel: u64, message: u64, out: Ptr) {
    if (out as usize) < 0x10000 {
        return;
    }
    let Some(tone) = row_tone(channel, message) else { return };
    let (bar, tint) = tone.colours();
    let element = out.cast::<settings::RawAnyElement>();
    // SAFETY: `out` holds the 32-byte `AnyElement` the row wrote; `banded`
    // moves it into the band and writes the band's element in its place.
    let mut row = unsafe { element.cast::<[u8; 32]>().read() };
    if !settings::banded(&mut row, tint, bar, element) {
        // Nothing was taken: the row's own element stays where it was.
        unsafe { element.cast::<[u8; 32]>().write(row) };
    }
}

/// Tells the projecting plugin that item `id` of a row's menu was clicked,
/// as a UI event with the row's channel.
pub(crate) fn click_row(channel: u64, message: u64, id: &str) {
    let plugin = PROJECTOR.read().unwrap_or_else(PoisonError::into_inner).as_ref().map(|r| r.plugin.clone());
    let Some(plugin) = plugin else { return };
    if row_items(channel, message).iter().any(|(item, _)| item == id) {
        crate::settings::dispatch(&plugin, id, channel, 1);
    }
}

#[derive(Deserialize)]
struct PluginProjection {
    text: String,
    #[serde(default)]
    attachments: Vec<Value>,
    #[serde(default)]
    replace_attachments: bool,
    #[serde(default)]
    flags: u32,
    /// The text describes this row, not the envelope: it is drawn on the row
    /// alone and never becomes what the envelope shows anywhere else.
    #[serde(default)]
    row_only: bool,
    /// Items for the row's message menu. A click is sent to the plugin as
    /// a UI event with the item's ID and the row's channel.
    #[serde(default)]
    menu: Vec<RowItem>,
    /// How the row is set apart, if it is.
    #[serde(default)]
    tone: Option<Tone>,
    /// What a `row_only` row's message shows where that very message is
    /// quoted: the header of a reply to it, and its Copy Text. A projection
    /// that is not `row_only` is quoted as its text.
    #[serde(default)]
    quote: Option<String>,
    /// The account opening the row turned link previews on: the links in
    /// `text` go to Discord's link preview service and the row shows the
    /// embeds it makes.
    #[serde(default)]
    link_previews: bool,
    /// The ID of the account whose view this is, for a row that would read
    /// otherwise to another account signed in here.
    #[serde(default)]
    account: Option<String>,
}

impl PluginProjection {
    fn made_for(&self) -> Option<u64> {
        self.account.as_deref()?.parse().ok()
    }
}

/// The longest text a projection may put on a row. A message's own text is
/// far shorter; this bounds what a plugin can make the UI thread lay out.
const MAX_PROJECTED_TEXT: usize = 256 * 1024;

/// Reads a projector's answer. None if it is not a projection the host draws.
fn parse_projection(raw: &str) -> Option<PluginProjection> {
    serde_json::from_str::<PluginProjection>(raw).ok().filter(|projection| {
        projection.text.len() <= MAX_PROJECTED_TEXT
            && projection.quote.as_ref().is_none_or(|quote| quote.len() <= MAX_PROJECTED_TEXT)
            && projection.menu.len() <= MOST_ROW_ITEMS
            && projection.menu.iter().all(RowItem::valid)
    })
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

// Decrypted links go to Discord for previews only when the projection says
// its account turned them on. A plugin's legacy `embed_urls` are never sent:
// only links in the text the row shows are.
fn row_payload(generation: u64, key: Key, proj: &PluginProjection, embeds: &[Value]) -> ReadyPayload {
    let json = |embeds: &[Value]| {
        zeroize::Zeroizing::new(build_synthetic_message_json(
            key.channel, key.message, key.author, &proj.text, &proj.attachments, embeds,
        ))
    };
    ReadyPayload {
        generation,
        account: proj.made_for(),
        json: json(embeds),
        // Phoenix may not parse an embed from Discord: the row is then
        // drawn without its previews rather than not at all.
        without_embeds: (!embeds.is_empty()).then(|| json(&[])),
        replace_attachments: proj.replace_attachments,
        replace_embeds: !embeds.is_empty(),
        replace_stickers: false,
        flags: proj.flags,
        links: preview_urls(proj),
    }
}

/// The links whose previews a row shows: none unless its account turned
/// previews on.
fn preview_urls(proj: &PluginProjection) -> Vec<String> {
    if proj.link_previews { unfurl::extract_urls(&proj.text) } else { Vec::new() }
}

/// The links of a row whose previews are being fetched.
struct UnfurlJob {
    /// `unfurl::epoch()` when it was queued: previews turned off since
    /// stop it.
    epoch: u64,
    channel: u64,
    message: u64,
    urls: Vec<String>,
}

/// A link preview takes Discord a few seconds at most; two at a time keep
/// a conversation full of links from queueing behind one slow site.
const UNFURL_WORKERS: usize = 2;

static UNFURL_TX: OnceLock<Mutex<mpsc::Sender<UnfurlJob>>> = OnceLock::new();

fn enqueue_unfurl(job: UnfurlJob) {
    let tx = UNFURL_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<UnfurlJob>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        for idx in 0..UNFURL_WORKERS {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("protoncord-unfurl-{idx}"))
                .stack_size(256 * 1024)
                .spawn(move || unfurl_loop(rx));
        }
        Mutex::new(tx)
    });
    if let Ok(sender) = tx.lock() {
        let _ = sender.send(job);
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
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if unfurl::fetch(&job.urls, job.epoch) {
                add_previews(job.channel, job.message, &job.urls);
            }
        }));
    }
}

/// Whether an attachment's URL still works, as far as the host knows: one
/// of its own ends with the file it serves.
fn serves(attachment: &Value) -> bool {
    attachment.get("url").and_then(Value::as_str).is_none_or(media::serves)
}

fn process_job(job: Job) {
    let key = job.key;
    let generation = job.generation;
    let projected = {
        let slot = PROJECTOR.read().unwrap_or_else(PoisonError::into_inner);
        let Some(reg) = slot.as_ref().filter(|r| r.generation == generation) else {
            // Its plugin is gone; the next one is asked anew.
            let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            if job.refresh && cache.live(key, job.ticket, true) {
                cache.refreshing.remove(&key);
            }
            return;
        };
        if !CACHE.lock().unwrap_or_else(PoisonError::into_inner).live(key, job.ticket, job.refresh) {
            return;
        }
        let ask = || {
            let raw = (reg.project)(key.channel, key.message, key.author, &job.envelope);
            (raw.is_some(), raw.map(zeroize::Zeroizing::new).as_deref().and_then(|raw| parse_projection(raw)))
        };
        let first = ask();
        // Files opened while the row was not drawn may have been dropped
        // since, and their URLs with them. The plugin gives such a result
        // once: asked again, it opens them anew.
        if first.1.as_ref().is_some_and(|row| !row.attachments.iter().all(serves)) { ask() } else { first }
    };
    let (answered, projection) = projected;
    let Some(proj) = projection else {
        if !job.retry {
            let reason = if answered { "invalid or oversized projection" } else { "no projection" };
            log("projection", "WARN", reason);
        }
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if job.refresh {
            // The row keeps what it shows.
            if cache.live(key, job.ticket, true) {
                cache.refreshing.remove(&key);
            }
        } else if cache.pending(key, job.ticket) {
            cache.insert(key, Entry::Skip { generation, until: Instant::now() + RETRY_SKIP_TTL });
            // Drawn as it is, the row has none of what a projection added.
            set_row_extras(key.channel, key.message, generation, RowExtras::default());
            READY.notify_all();
        }
        return;
    };

    // Previews already fetched show at once. The rest are fetched apart from
    // the row, which is drawn meanwhile and gains them when they come.
    let urls = preview_urls(&proj);
    let (embeds, missing) = match unfurl::cached_embeds(&urls) {
        Some(embeds) => (embeds, None),
        None => (Vec::new(), Some(urls)),
    };
    let native = !proj.row_only
        && embeds.is_empty()
        && proj.attachments.is_empty()
        && !proj.replace_attachments
        && proj.flags == 0
        && crate::reveal::shown_as(&job.envelope, &proj.text);
    let entry = if native {
        Entry::Native { generation }
    } else {
        Entry::ReadyJson(row_payload(generation, key, &proj, &embeds))
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if !cache.live(key, job.ticket, job.refresh) {
        return;
    }
    if job.refresh {
        cache.refreshing.remove(&key);
    }
    set_row_extras(key.channel, key.message, generation, RowExtras { items: proj.menu.clone(), tone: proj.tone });
    // A row-only projection may include files and voice flags. Its text must
    // never enter the envelope-wide markdown cache, even for a single frame.
    if !proj.row_only {
        crate::reveal::set_projected(generation, &job.envelope, &proj.text);
    }
    cache.insert(key, entry);
    if !job.refresh {
        cache.projected_for(key, proj.made_for());
    }
    READY.notify_all();
    if let Some(urls) = missing {
        // Queued with the entry in place, so the row it adds them to is
        // this one.
        enqueue_unfurl(UnfurlJob { epoch: unfurl::epoch(), channel: key.channel, message: key.message, urls });
    }
    if !native || job.refresh {
        cache.rebuild_once.insert(key.message);
        drop(cache);
        window::refresh();
    } else {
        drop(cache);
    }
    // Replies quoting the message show it opened from now on; those built
    // before it was are prepared again. A row-only text is quoted only as
    // what the projection says to quote: the row may be a failure or a
    // warning, or its text may describe files.
    let quote = if proj.row_only { proj.quote.as_deref() } else { Some(proj.text.as_str()) };
    let replies = crate::replies::opened(key.channel, key.message, key.author, &job.envelope, quote);
    crate::replies::redraw(&replies);
}

/// Opens `message` of `channel`, written by `author`, though no row of it
/// is drawn: a reply quotes it. Nothing is asked while the message has a
/// projection of any version, finished, pending or failed, so a reply's
/// older copy never takes the place of what its own row shows.
pub(crate) fn request(channel: u64, message: u64, author: u64, envelope: &str) {
    if !available() || !looks_like_pcem(envelope.as_bytes()) {
        return;
    }
    let Some(generation) = PROJECTOR
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|registered| registered.generation)
    else {
        return;
    };
    let key = Key { channel, message, author, digest: sha256(envelope.as_bytes()) };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.entries.keys().any(|old| old.channel == channel && old.message == message) {
        return;
    }
    let ticket = cache.begin(key, generation);
    drop(cache);
    enqueue(Job {
        generation,
        key,
        ticket,
        envelope: envelope.to_owned(),
        retry: false,
        refresh: false,
    });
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
struct MessageBuf([u8; MAX_MESSAGE_SIZE]);

/// Room for the largest `PreparedMessage` a plan accepts; only the build's
/// own size is written and copied.
#[repr(C, align(16))]
struct PreparedBuf([u8; MAX_PREPARED]);

/// How many arguments `lookup_boxed` hands the lookup.
const LOOKUP_ARGUMENTS: usize = 6;

/// Calls Phoenix's prepared message lookup. It returns an
/// `Option<Box<dyn Any>>` as a pointer pair in rax and rdx, which no
/// `extern "C"` signature describes.
///
/// # Safety
/// `lookup` is the checked lookup, called with the arguments the row gives it.
unsafe fn lookup_boxed(
    lookup: usize,
    msg: *const u8,
    ctx0: u64,
    ctx1: u64,
    client: *const u8,
    theme: *const u8,
    stamp: u64,
) -> (usize, usize) {
    let (data, vtable): (usize, usize);
    // SAFETY: rsp is aligned for a call on entry to an asm block; the frame
    // gives the shadow space and the two stack arguments.
    unsafe {
        std::arch::asm!(
            "sub rsp, 0x30",
            "mov [rsp + 0x20], {theme}",
            "mov [rsp + 0x28], {stamp}",
            "call {lookup}",
            "add rsp, 0x30",
            lookup = in(reg) lookup,
            theme = in(reg) theme,
            stamp = in(reg) stamp,
            inout("rcx") msg => _,
            inout("rdx") ctx0 => vtable,
            inout("r8") ctx1 => _,
            inout("r9") client => _,
            lateout("rax") data,
            clobber_abi("C"),
        );
    }
    (data, vtable)
}

/// Prepares `msg` as the row would into `out`. False if the build's
/// lookup gave nothing or something other than a `PreparedMessage`.
///
/// # Safety
/// As `materialize`.
#[allow(clippy::too_many_arguments)]
unsafe fn prepare_into(
    ops: MessageOps,
    out: *mut u8,
    msg: *const u8,
    ctx0: u64,
    ctx1: u64,
    client: *const u8,
    theme: *const u8,
    stamp: u64,
) -> bool {
    match ops.prepare {
        Prepare::Direct(prepare) => {
            unsafe { prepare(out, msg, ctx0, ctx1, client, theme, stamp) };
            true
        }
        Prepare::Boxed {
            lookup,
            type_id,
            type_id_slot,
            free,
        } => unsafe {
            let (mut data, vtable) = lookup_boxed(lookup, msg, ctx0, ctx1, client, theme, stamp);
            if data == 0 || vtable < 0x10000 {
                return false;
            }
            let method = (vtable as *const usize).add(type_id_slot / 8).read();
            let mut id = [0u8; 16];
            std::mem::transmute::<usize, TypeIdFn>(method)(&mut id, data as Ptr);
            if id != type_id {
                // Not a `PreparedMessage`: the row would not draw it either.
                // Its type is unknown, so it cannot be dropped here.
                log("projection", "WARN", "the prepared message lookup gave another type");
                return false;
            }
            std::ptr::copy_nonoverlapping(data as *const u8, out, ops.prepared_size);
            match free {
                Release::Box(f) => f(&mut data),
                Release::Allocation(f) => f(data as *mut u8, ops.prepared_size, 8),
            }
            true
        },
    }
}

unsafe fn try_parse(ops: MessageOps, json: &str) -> Option<MessageBuf> {
    let mut buf = MessageBuf([0u8; MAX_MESSAGE_SIZE]);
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
    let ctx_info = unsafe { (ops.context)(row_ctx) };
    if (ctx_info as usize) < 0x10000 {
        return None;
    }
    let (mut dummy, replace_embeds) = match unsafe { try_parse(ops, &payload.json) } {
        Some(parsed) => (parsed, payload.replace_embeds),
        None => match payload.without_embeds.as_deref().and_then(|json| unsafe { try_parse(ops, json) }) {
            Some(parsed) => {
                log("projection", "WARN", "Phoenix could not read a link preview; the row is drawn without it");
                (parsed, false)
            }
            None => {
                log("projection", "WARN", "synthetic Message JSON failed to parse");
                return None;
            }
        },
    };
    let layout = message_layout();
    let mut cloned = MessageBuf([0u8; MAX_MESSAGE_SIZE]);
    unsafe {
        (ops.clone)(cloned.0.as_mut_ptr(), src_msg);
        // Swap `content: Arc<str>` (16 bytes).
        std::ptr::swap_nonoverlapping(
            cloned.0.as_mut_ptr().add(layout.content),
            dummy.0.as_mut_ptr().add(layout.content),
            16,
        );
        // Swap `attachments: Vec<Attachment>` (24 bytes).
        if payload.replace_attachments {
            std::ptr::swap_nonoverlapping(
                cloned.0.as_mut_ptr().add(layout.attachments),
                dummy.0.as_mut_ptr().add(layout.attachments),
                24,
            );
        }
        // Swap `embeds: Vec<Embed>` (24 bytes).
        if replace_embeds {
            std::ptr::swap_nonoverlapping(
                cloned.0.as_mut_ptr().add(layout.embeds),
                dummy.0.as_mut_ptr().add(layout.embeds),
                24,
            );
        }
        // Swap `sticker_items: Vec<StickerItem>` (24 bytes).
        if payload.replace_stickers {
            std::ptr::swap_nonoverlapping(
                cloned.0.as_mut_ptr().add(layout.stickers),
                dummy.0.as_mut_ptr().add(layout.stickers),
                24,
            );
        }
        if payload.flags != 0 {
            let flags_ptr = cloned.0.as_mut_ptr().add(layout.flags).cast::<u32>();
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

        // Build the matching `PreparedMessage`, with the parsed markdown,
        // native media mosaic items and embed views, as the row would.
        let ctx0 = ctx_info.cast::<u64>().read();
        let ctx1 = ctx_info.add(8).cast::<u64>().read();
        let mut theme = [0u8; 32];
        std::ptr::copy_nonoverlapping(ctx_info.add(ops.theme), theme.as_mut_ptr(), 32);
        let client = (app_cx as *const u8).add(ops.client);
        let stamp = match ops.stamp {
            Stamp::Field(offset) => row_ctx.cast::<u8>().add(offset).cast::<u64>().read(),
            Stamp::Call(method) => method(row_ctx),
        };

        let mut prep = PreparedBuf([0u8; MAX_PREPARED]);
        if !prepare_into(
            ops,
            prep.0.as_mut_ptr(),
            arc_msg.add(16),
            ctx0,
            ctx1,
            client,
            theme.as_ptr(),
            stamp,
        ) {
            return None;
        }
        let media_ptr = prep.0.as_ptr().add(ops.media).cast::<usize>().read();
        let media_len = prep.0.as_ptr().add(ops.media + 8).cast::<usize>().read();
        (ops.post_prepare)(media_ptr as *mut u8, media_len);

        let arc_prep = (ops.arc_prepared_new)(prep.0.as_mut_ptr());
        if arc_prep.is_null() {
            return None;
        }
        let strong_prep = &*(arc_prep as *const AtomicUsize);
        strong_prep.fetch_add(1, Ordering::Relaxed);

        Some((arc_msg as usize, arc_prep as usize))
    }
}

/// Whether `bytes` is a Secure Messaging envelope or key announcement.
pub(crate) fn looks_like_pcem(bytes: &[u8]) -> bool {
    matches!(bytes.get(..6), Some(b"PCEM3:" | b"PCEM2:" | b"PCEM1:" | b"PCEK1:"))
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

/// The `Arc<Message>` a row was rebuilt from, known by its address. Phoenix
/// gives a row a new message when a reaction is added or removed, with the
/// same text: the copy rebuilt from the old one would keep its reactions.
///
/// The host holds a weak reference to it, as `Arc::downgrade` does. That
/// keeps its memory, so no later message can be given its address while
/// the copy is kept, and `Arc::make_mut` gives a changed message a new
/// address instead of changing this one. The message is never read
/// through it.
#[derive(Debug)]
struct Source(usize);

impl Source {
    /// # Safety
    /// `msg` is the data of a live `Arc<Message>`.
    unsafe fn take(msg: *const u8) -> Option<Self> {
        let inner = (msg as usize).checked_sub(16)?;
        // SAFETY: the weak count is the second word of the live `ArcInner`.
        let weak = unsafe { &*((inner + 8) as *const AtomicUsize) };
        let mut count = weak.load(Ordering::Relaxed);
        loop {
            // usize::MAX: locked by `Arc::get_mut`, briefly.
            if count == usize::MAX {
                std::hint::spin_loop();
                count = weak.load(Ordering::Relaxed);
                continue;
            }
            if count > isize::MAX as usize {
                return None;
            }
            match weak.compare_exchange_weak(count, count + 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return Some(Self(inner)),
                Err(now) => count = now,
            }
        }
    }

    fn is(&self, msg: *const u8) -> bool {
        (msg as usize).wrapping_sub(16) == self.0
    }
}

impl Drop for Source {
    /// Gives the weak reference back while the message, or another weak
    /// reference, keeps the memory. Were it the last, the memory would have
    /// to be freed, which only Phoenix can do: it is kept instead.
    fn drop(&mut self) {
        // SAFETY: the reference held keeps the `ArcInner`.
        let weak = unsafe { &*((self.0 + 8) as *const AtomicUsize) };
        let mut count = weak.load(Ordering::Relaxed);
        loop {
            if count == usize::MAX {
                std::hint::spin_loop();
                count = weak.load(Ordering::Relaxed);
                continue;
            }
            if count <= 1 {
                return;
            }
            match weak.compare_exchange_weak(count, count - 1, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(now) => count = now,
            }
        }
    }
}

/// A message rebuilt with other text for its row, and the message it was
/// rebuilt from.
pub(crate) struct RebuiltRow {
    source: Source,
    message: usize,
    prepared: usize,
}

impl RebuiltRow {
    /// Whether it was rebuilt from the message at `msg`, the message its row
    /// is given now: if not, it has an older message's reactions.
    pub(crate) fn matches(&self, msg: *const u8) -> bool {
        self.source.is(msg)
    }

    /// Gives the row of `this` the rebuilt `Arc<Message>` and
    /// `Arc<PreparedMessage>`, until the guard is dropped.
    ///
    /// `None` when the row holds no message where a message row does, or
    /// another message than the one this was rebuilt from.
    ///
    /// # Safety
    /// `this` and `prepared` are the row renderer's own arguments, both
    /// holding live arcs, and the arcs given outlive the draw.
    pub(crate) unsafe fn swap(&self, this: Ptr, prepared: Ptr) -> Option<SwapGuard> {
        let (msg_slot, msg_orig) = row_message_slot(this)?;
        if !self.matches((msg_orig + 16) as *const u8) {
            return None;
        }
        let msg_slot = msg_slot as *mut usize;
        let prep_slot = prepared.cast::<usize>();
        let guard = SwapGuard {
            msg_slot,
            msg_orig,
            prep_slot,
            prep_orig: unsafe { prep_slot.read() },
        };
        unsafe {
            msg_slot.write(self.message);
            prep_slot.write(self.prepared);
        }
        Some(guard)
    }
}

/// What [`rebuild_with_text`] leaves out of a message.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Leave {
    /// Its attachments and embeds.
    pub(crate) media: bool,
    /// Its stickers.
    pub(crate) stickers: bool,
}

/// The message at `src_msg` with `text` in place of its own, and its
/// attachments, embeds and stickers kept or, as `leave` says, left out, as
/// a new `Arc<Message>` and its `Arc<PreparedMessage>`, both kept for the
/// life of Phoenix.
///
/// # Safety
/// As `materialize`, on Phoenix's UI thread inside the row renderer;
/// `src_msg` is the data of the row's live `Arc<Message>`.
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
    leave: Leave,
) -> Option<RebuiltRow> {
    let payload = ReadyPayload {
        generation: 0,
        account: None,
        json: zeroize::Zeroizing::new(build_synthetic_message_json(channel, message, author, text, &[], &[])),
        without_embeds: None,
        // The synthetic message has none: swapping its lists in leaves the
        // row without any.
        replace_attachments: leave.media,
        replace_embeds: leave.media,
        replace_stickers: leave.stickers,
        flags: 0,
        links: Vec::new(),
    };
    // SAFETY: `src_msg` is the data of a live `Arc<Message>`.
    let source = unsafe { Source::take(src_msg) }?;
    let (message, prepared) = unsafe { materialize(ops, src_msg, row_ctx, app_cx, &payload) }?;
    Some(RebuiltRow { source, message, prepared })
}

/// A message's counts and data, standing in for an `Arc<Message>` in tests.
#[cfg(test)]
pub(crate) struct TestMessage(Box<[AtomicUsize; 3]>);

#[cfg(test)]
impl TestMessage {
    pub(crate) fn new() -> Self {
        Self(Box::new([AtomicUsize::new(1), AtomicUsize::new(1), AtomicUsize::new(0)]))
    }

    /// Its data, past the counts.
    pub(crate) fn ptr(&self) -> *const u8 {
        (&raw const self.0[2]).cast()
    }

    pub(crate) fn weak(&self) -> usize {
        self.0[1].load(Ordering::Relaxed)
    }

    /// Drops the last strong reference, as Phoenix would.
    pub(crate) fn drop_last(&self) {
        self.0[0].store(0, Ordering::Relaxed);
        self.0[1].fetch_sub(1, Ordering::Relaxed);
    }

    /// A row as if rebuilt from it.
    pub(crate) fn rebuilt(&self) -> RebuiltRow {
        // SAFETY: the counts are this one's own.
        let source = unsafe { Source::take(self.ptr()) }.expect("a weak reference");
        RebuiltRow { source, message: 0x10_0000, prepared: 0x20_0000 }
    }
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
    let layout = message_layout();
    let [content_arc, content_len] = unsafe { msg.add(layout.content).cast::<[usize; 2]>().read() };
    let author_arc = unsafe { msg.add(layout.author).cast::<usize>().read() };
    let message_id = unsafe { msg.add(layout.message_id).cast::<u64>().read() };
    let channel_id = unsafe { msg.add(layout.channel_id).cast::<u64>().read() };
    if content_arc < 0x10000
        || !(1..=MAX_TEXT).contains(&content_len)
        || author_arc < 0x10000
        || message_id == 0
        || channel_id == 0
    {
        return None;
    }
    let author_id = unsafe { (author_arc as *const u8).add(layout.user_id).cast::<u64>().read() };
    let content = unsafe { std::slice::from_raw_parts((content_arc + 16) as *const u8, content_len) };
    Some((channel_id, message_id, author_id, content))
}

/// The cache key of the envelope `msg` holds, the envelope itself, and the
/// registered projector's generation, if there are both.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message` that outlives `'a`.
unsafe fn envelope_key<'a>(msg: *const u8) -> Option<(Key, &'a [u8], u64)> {
    let layout = message_layout();
    let [content_arc, content_len] = unsafe { msg.add(layout.content).cast::<[usize; 2]>().read() };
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
    let message_id = unsafe { msg.add(layout.message_id).cast::<u64>().read() };
    let channel_id = unsafe { msg.add(layout.channel_id).cast::<u64>().read() };
    let author_arc = unsafe { msg.add(layout.author).cast::<usize>().read() };
    if author_arc < 0x10000 || message_id == 0 || channel_id == 0 {
        return None;
    }
    let author_id = unsafe { (author_arc as *const u8).add(layout.user_id).cast::<u64>().read() };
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
    let Some((msg_slot, msg_orig)) = row_message_slot(this) else {
        return (None, false);
    };
    let msg_slot = msg_slot as *mut usize;
    let prep_slot = a.cast::<usize>();
    let prep_orig = unsafe { prep_slot.read() };
    if msg_orig < 0x10000 || prep_orig < 0x10000 {
        return (None, false);
    }
    let msg = (msg_orig + 16) as *const u8;
    let Some((key, content_bytes, generation)) = (unsafe { envelope_key(msg) }) else {
        return (None, false);
    };
    ROW_KEY.set(Some((key.channel, key.message)));
    let swap = |arc_msg: usize, arc_prep: usize| {
        // SAFETY: both slots were read above and are written back when the
        // guard drops.
        unsafe {
            msg_slot.write(arc_msg);
            prep_slot.write(arc_prep);
        }
        SwapGuard {
            msg_slot,
            msg_orig,
            prep_slot,
            prep_orig,
        }
    };

    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let force_rebuild = cache.rebuild_once.remove(&key.message);
    let mut waited = false;
    loop {
        let now = Instant::now();
        if let Some((arc_msg, arc_prep)) = cache.built(key, generation, msg_orig, now) {
            cache.touch(key);
            cache.refresh_if_stale(key, generation, content_bytes);
            drop(cache);
            return (Some(swap(arc_msg, arc_prep)), force_rebuild);
        }
        match cache.entries.get(&key) {
            Some(Entry::Ready { payload, .. }) if payload.generation == generation => {
                // A reaction changed the message, Phoenix replaced it, or
                // another view holds a copy of its own: build this row from
                // it with the same payload. Rows already built, and the
                // media viewer, keep theirs meanwhile.
                let json = payload.json.as_ptr();
                let copy = payload.copy();
                drop(cache);
                let made = unsafe { materialize(ops, msg, row_ctx, app_cx, &copy) };
                drop(copy);
                cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                // A row that cannot be built from this message draws the
                // newest one rather than trying again on every frame.
                let Some((arc_msg, arc_prep)) = made.or_else(|| {
                    cache.newest(key, generation)
                }) else {
                    continue;
                };
                // SAFETY: `msg` is the data of the row's live `Arc<Message>`.
                let pin = unsafe { Source::take(msg) };
                if !cache.add_built(key, generation, json, Built { source: msg_orig, pin, arc_msg, arc_prep, drawn: now }) {
                    // A new projection replaced the payload meanwhile.
                    continue;
                }
                cache.touch(key);
                cache.refresh_if_stale(key, generation, content_bytes);
                drop(cache);
                return (Some(swap(arc_msg, arc_prep)), true);
            }
            Some(Entry::Pending { generation: g, .. }) if *g == generation => {
                return (None, force_rebuild);
            }
            Some(Entry::Native { generation: g }) if *g == generation => {
                cache.touch(key);
                cache.refresh_if_stale(key, generation, content_bytes);
                return (None, force_rebuild);
            }
            Some(Entry::Skip { generation: g, until }) if *g == generation && *until > Instant::now() => {
                return (None, force_rebuild);
            }
            Some(Entry::ReadyJson(_)) => {
                let Some(Entry::ReadyJson(payload)) = cache.entries.remove(&key) else {
                    unreachable!("the entry was just seen");
                };
                let ticket = cache.begin(key, generation);
                let viewer = cache.viewer;
                drop(cache);
                let made = if payload.generation == generation {
                    unsafe { materialize(ops, msg, row_ctx, app_cx, &payload) }
                } else {
                    None
                };
                cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                if !cache.pending(key, ticket) {
                    // Draw the newer payload immediately instead of flashing
                    // the placeholder until the next frame.
                    if cache.refreshed(key, generation) {
                        continue;
                    }
                    return (None, true);
                }
                let Some((arc_msg, arc_prep)) = made else {
                    cache.insert(key, Entry::Skip { generation, until: Instant::now() + RETRY_SKIP_TTL });
                    return (None, force_rebuild);
                };
                // SAFETY: `msg` is the data of the row's live `Arc<Message>`.
                let pin = unsafe { Source::take(msg) };
                let built = vec![Built { source: msg_orig, pin, arc_msg, arc_prep, drawn: Instant::now() }];
                if cache.viewer != viewer {
                    // Another account was switched to while it was built.
                    cache.projected_for(key, payload.account);
                }
                cache.insert(key, Entry::Ready { payload, built });
                cache.refresh_if_stale(key, generation, content_bytes);
                drop(cache);
                return (Some(swap(arc_msg, arc_prep)), true);
            }
            _ => {}
        }
        if waited {
            return (None, force_rebuild);
        }
        let Ok(envelope) = std::str::from_utf8(content_bytes) else {
            return (None, force_rebuild);
        };
        let retry = matches!(
            cache.entries.get(&key),
            Some(Entry::Skip { generation: g, .. }) if *g == generation
        );
        let ticket = cache.begin(key, generation);
        // SAFETY: `msg` is the row's live message, readable for its size.
        let files = unsafe { crate::menus::attachments(msg) };
        ATTACHED.lock().unwrap_or_else(PoisonError::into_inner).keep((key.channel, key.message), &files);
        enqueue(Job {
            generation,
            key,
            ticket,
            envelope: envelope.to_owned(),
            retry,
            refresh: false,
        });
        // A message's text opens in well under a millisecond. Waiting for it
        // here draws a new row opened, where it would otherwise show its
        // envelope's label for a frame or more. A row with files is opened
        // the same way: the plugin opens its files apart from the
        // projection and asks for the row again when they are ready. A row
        // that failed before would only fail again: it is drawn when its
        // projection is done.
        let budget = if retry { None } else { wait_budget() };
        let Some(budget) = budget else {
            return (None, force_rebuild);
        };
        let started = Instant::now();
        cache = READY
            .wait_timeout_while(cache, budget, |cache| cache.pending(key, ticket))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        spend(started.elapsed());
        waited = true;
    }
}

/// The attachments of the messages the projector was last asked for, as
/// Phoenix holds them and in the JSON a plugin is given: a row with
/// encrypted files needs nothing of Discord to start opening them.
#[derive(Default)]
struct Attached {
    rows: HashMap<(u64, u64), String>,
    order: VecDeque<(u64, u64)>,
}

static ATTACHED: LazyLock<Mutex<Attached>> = LazyLock::new(Default::default);

impl Attached {
    /// Remembers what message `row` has attached now, which may be nothing.
    fn keep(&mut self, row: (u64, u64), files: &[crate::menus::AttachmentTarget]) {
        if files.is_empty() {
            if self.rows.remove(&row).is_some() {
                self.order.retain(|other| *other != row);
            }
            return;
        }
        let listed: Vec<serde_json::Value> = files
            .iter()
            .map(|file| {
                serde_json::json!({
                    "id": file.id.to_string(), "filename": file.filename, "size": file.size, "url": file.url,
                })
            })
            .collect();
        if self.rows.insert(row, serde_json::Value::Array(listed).to_string()).is_none() {
            self.order.push_back(row);
        }
        while self.order.len() > MAX_CACHE {
            if let Some(oldest) = self.order.pop_front() {
                self.rows.remove(&oldest);
            }
        }
    }
}

/// The attachments of message `message` of `channel`, if the projector was
/// asked for its row lately and it has any.
pub(crate) fn attached(channel: u64, message: u64) -> Option<String> {
    ATTACHED.lock().unwrap_or_else(PoisonError::into_inner).rows.get(&(channel, message)).cloned()
}

/// The longest the UI thread waits for one new row's projection, and the
/// most it waits in all within `WAIT_WINDOW`: opening a conversation full of
/// encrypted rows never holds a frame up noticeably.
const FIRST_WAIT: Duration = Duration::from_millis(8);
const WAIT_BUDGET: Duration = Duration::from_millis(16);
const WAIT_WINDOW: Duration = Duration::from_millis(100);

/// When the current window of waiting started, and how much of it was spent.
static WAITED: Mutex<(Option<Instant>, Duration)> = Mutex::new((None, Duration::ZERO));

/// How long the UI thread may wait for a projection now, if at all.
fn wait_budget() -> Option<Duration> {
    let mut waited = WAITED.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    if waited.0.is_none_or(|start| now.duration_since(start) >= WAIT_WINDOW) {
        *waited = (Some(now), Duration::ZERO);
    }
    let left = WAIT_BUDGET.saturating_sub(waited.1);
    (!left.is_zero()).then(|| left.min(FIRST_WAIT))
}

fn spend(time: Duration) {
    WAITED.lock().unwrap_or_else(PoisonError::into_inner).1 += time;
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
    if crate::session::several()
        && let Some(ops) = hooks.ops
    {
        // Before anything is asked of the row: what it shows may be this
        // account's own view.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { note_window(this, f, ops) }));
    }
    let trans_force = crate::translation::should_force_row(this)
        || crate::blocked_messages::should_force_row(this)
        || crate::render::should_force_row(this)
        || crate::header::should_force_row(this)
        || crate::reveal::should_force_row(this)
        || crate::replies::should_force_row(this);
    ROW_KEY.set(None);
    // A reply header Phoenix builds while preparing this row is told the
    // message it quotes then (`blocked_messages::reply_hidden`).
    crate::replies::leave();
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
    let row_key = ROW_KEY.take();
    // A row Secure Messaging does not project is drawn translated, if the
    // user translated it, or else as renderers have it, or with the
    // plaintext of an envelope revealed after it was drawn.
    let guard = match (guard, hooks.ops) {
        (None, Some(ops)) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            crate::translation::prepare_row(this, a, c, f, ops)
                .or_else(|| crate::render::prepare_row(this, a, c, f, ops))
                .or_else(|| crate::reveal::prepare_row(this, a, c, f, ops))
        }))
        .ok()
        .flatten(),
        (guard, _) => guard,
    };
    let force = trans_force || proj_force;
    let _row = crate::header::RowGuard::enter(this);
    let result = FORCE_ROW.with(|slot| {
        let prev = slot.replace(force);
        let res = unsafe { (hooks.row_orig)(out, this, a, b, c, d, e, f, g, h, i) };
        slot.set(prev);
        res
    });
    crate::replies::leave();
    drop(guard);
    if let Some((channel, message)) = row_key {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { band_row(channel, message, out) }));
    }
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
        Entry::Ready { payload, built } if payload.generation == generation => {
            viewed(built, msg as usize - 16).map(|row| (row.arc_msg + 16) as *const u8)
        }
        _ => None,
    }
}

/// Of a projection's rows, the one built from the `Arc` at `source`, or
/// else the newest.
fn viewed(built: &[Built], source: usize) -> Option<&Built> {
    built.iter().rev().find(|row| row.source == source).or(built.last())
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

    #[test]
    fn message_slots_follow_the_valid_arc_across_layouts() {
        let mut message = [0usize; (MAX_MESSAGE_SIZE + 16) / 8];
        message[..2].fill(1);
        for layout in [&LAYOUT_V1, &LAYOUT_V2] {
            message[2 + layout.message_id / 8] = 1 << 40;
            message[2 + layout.channel_id / 8] = 1 << 41;
            message[2 + layout.author / 8] = 0x20000;
        }
        let arc = message.as_ptr() as usize;
        let mut row = [0usize; 0x800 / 8];
        let base = row.as_ptr() as usize;
        for field in [0x7b8, 0x7c8, 0x7d0, 0x7c0, 0x7e0] {
            let pointer = row.as_ptr().cast();
            assert_eq!(row_message_slot(pointer), None);
            row[field / 8] = arc;
            assert_eq!(row_message_slot(pointer), Some((base + field, arc)));
            row[field / 8] = 1;
        }
    }

    #[test]
    fn the_row_renderer_names_the_field_and_layout_of_its_message() {
        // `mov r64, [rdx + field]` into `register` (0 rax, 1 rcx, 8 r8, 9 r9),
        // then, for a message, a read of each of three fields through rax:
        // `mov rcx, [rax + 16 + offset]`.
        let load = |register: u8, field: u32| {
            let mut bytes = vec![if register < 8 { 0x48 } else { 0x4c }, 0x8b, 0x82 | (register & 7) << 3];
            bytes.extend_from_slice(&field.to_le_bytes());
            bytes
        };
        let message = |layout: &MessageLayout| {
            let mut bytes = Vec::new();
            for offset in [layout.message_id, layout.channel_id, layout.author] {
                bytes.extend_from_slice(&[0x48, 0x8b, 0x88]);
                bytes.extend_from_slice(&(16 + offset as u32).to_le_bytes());
            }
            bytes
        };
        let field = |parts: &[Vec<u8>]| row_message_field(&code::instructions(&parts.concat(), 0).collect::<Vec<_>>());
        // 0.1.0.2498: the message at 0x7c0, and something else at 0x7e0.
        let v1 = field(&[load(9, 0x7e0), load(0, 0x7c0), message(&LAYOUT_V1)]);
        assert_eq!(v1, Ok((0x7c0, &LAYOUT_V1)));
        // 2.0.100863, 2.0.101321, 2.0.101652, the last also loading 0x7e0 and
        // the ID at 0x7d0 that 100863 kept the message in.
        assert_eq!(field(&[load(0, 0x7d0), message(&LAYOUT_V2)]), Ok((0x7d0, &LAYOUT_V2)));
        assert_eq!(field(&[load(1, 0x7d0), load(0, 0x7b8), message(&LAYOUT_V2)]), Ok((0x7b8, &LAYOUT_V2)));
        let v652 = field(&[load(9, 0x7e0), load(1, 0x7d0), load(0, 0x7c8), message(&LAYOUT_V2)]);
        assert_eq!(v652, Ok((0x7c8, &LAYOUT_V2)));
        // 2.0.101989: the message at 0x7e0 and a byte at 0x7c0.
        let byte = vec![0x44, 0x8a, 0x82, 0xc0, 0x07, 0, 0]; // mov r8b, [rdx + 0x7c0]
        assert_eq!(field(&[byte, load(0, 0x7e0), message(&LAYOUT_V2)]), Ok((0x7e0, &LAYOUT_V2)));
        // No message read through a known field, or one read through two.
        assert!(field(&[load(0, 0x7c0), load(1, 0x7e0)]).is_err());
        assert!(field(&[load(0, 0x7a0), message(&LAYOUT_V2)]).is_err());
        assert!(field(&[load(0, 0x7e0), message(&LAYOUT_V2), load(0, 0x7c8), message(&LAYOUT_V2)]).is_err());
    }

    #[test]
    fn comparison_and_theme_require_the_expected_fields() {
        let cache = |bytes: &[u8]| cache_argument(&code::instructions(bytes, 0).next().unwrap());
        assert!(cache(&[0x48, 0x83, 0xc1, 8])); // add rcx, 8
        assert!(cache(&[0x49, 0x8d, 0x4e, 8])); // lea rcx, [r14 + 8]
        assert!(cache(&[0x48, 0x8d, 0x4f, 8])); // lea rcx, [rdi + 8]
        assert!(!cache(&[0x48, 0x8d, 0x4d, 8])); // lea rcx, [rbp + 8]
        assert!(cache(&[0x48, 0x8d, 0x4f, 16])); // lea rcx, [rdi + 0x10]
        assert!(!cache(&[0x48, 0x83, 0xc1, 16]));
        assert!(!cache(&[0x49, 0x8d, 0x4e, 24]));
        assert!(!cache(&[0x49, 0x8d, 0x56, 8]));
        let theme = |bytes: &[u8]| theme_start(&code::instructions(bytes, 0).collect::<Vec<_>>());
        assert_eq!(theme(&[0xf3, 0x0f, 0x6f, 0x40, 32]), Some(0));
        let mut pair = [0x0f, 0x10, 0x40, 32, 0x0f, 0x10, 0x48, 48];
        assert_eq!(theme(&pair), Some(0));
        pair[7] = 40;
        assert_eq!(theme(&pair), None);
        assert_eq!(theme(&pair[..4]), None);
    }

    #[test]
    fn boxed_copy_requires_the_same_source_size_and_alignment() {
        let bytes = [
            0x41, 0xb8, 0xb8, 8, 0, 0, // 0x8b8 bytes
            0x4c, 0x89, 0xf9, 0x48, 0x89, 0xfa, // destination, source
            0xe8, 0, 0, 0, 0, // copy
            0xba, 0xb8, 8, 0, 0, // size
            0x41, 0xb8, 8, 0, 0, 0, // alignment
            0x48, 0x89, 0xf9, // same source
            0xe8, 0, 0, 0, 0, // release
        ];
        let check = |bytes: &[u8]| boxed_copy(&code::instructions(bytes, 0).collect::<Vec<_>>(), 3);
        assert_eq!(check(&bytes), Some((0x8b8, Register::RDI, bytes.len())));
        for offset in [18, 24, 30] {
            let mut other = bytes;
            other[offset] ^= 8;
            assert_eq!(check(&other), None);
        }
        assert_eq!(check(&bytes[..31]), None);
        // 2.0.101989 copies into r14, not r15; never into the source.
        let mut r14 = bytes;
        r14[8] = 0xf1;
        assert_eq!(check(&r14), Some((0x8b8, Register::RDI, bytes.len())));
        let mut onto_source = bytes;
        onto_source[6..9].copy_from_slice(&[0x48, 0x89, 0xf9]);
        assert_eq!(check(&onto_source), None);
    }

    #[test]
    fn boxed_copy_reads_arguments_not_a_fixed_run_of_instructions() {
        const LENGTH: &[u8] = &[0x41, 0xb8, 0, 7, 0, 0]; // mov r8d, 0x700
        const SOURCE: &[u8] = &[0x48, 0x89, 0xfa]; // mov rdx, rdi
        const CALL: &[u8] = &[0xe8, 0, 0, 0, 0];
        const RELEASE: &[u8] = &[
            0xba, 0, 7, 0, 0, // mov edx, 0x700
            0x41, 0xb8, 8, 0, 0, 0, // mov r8d, 8
            0x48, 0x89, 0xf9, // mov rcx, rdi
        ];
        const BUFFER: &[u8] = &[0x4c, 0x8d, 0xad, 0x80, 0x2b, 0, 0]; // lea r13, [rbp + 0x2b80]
        const TO_BUFFER: &[u8] = &[0x4c, 0x89, 0xe9]; // mov rcx, r13
        // The copy is the second call: the first is `post_prepare_media`.
        let check = |setup: &[&[u8]], after: &[&[u8]]| {
            let bytes = [CALL, &[0x90], &setup.concat(), CALL, &after.concat()].concat();
            let body: Vec<_> = code::instructions(&bytes, 0).collect();
            let copy = body.iter().enumerate().filter(|(_, op)| is_call(op).is_some()).nth(1).unwrap().0;
            boxed_copy(&body, copy).map(|(size, source, _)| (size, source))
        };
        let found = Some((0x700, Register::RDI));
        // 2.0.102180, as it is compiled there.
        assert_eq!(check(&[LENGTH, BUFFER, TO_BUFFER, SOURCE], &[RELEASE, CALL]), found);
        // The address straight into rcx, another order, and a drop flag set
        // between: `mov byte ptr [rbp + 0x10], 1`.
        let direct: &[u8] = &[0x48, 0x8d, 0x8d, 0x80, 0x2b, 0, 0]; // lea rcx, [rbp + 0x2b80]
        let flag: &[u8] = &[0xc6, 0x45, 0x10, 1];
        assert_eq!(check(&[SOURCE, direct, flag, LENGTH], &[flag, RELEASE, CALL]), found);
        // An argument the code before the copy does not set.
        assert_eq!(check(&[BUFFER, TO_BUFFER, SOURCE], &[RELEASE, CALL]), None);
        assert_eq!(check(&[LENGTH, BUFFER, SOURCE], &[RELEASE, CALL]), None);
        // A length replaced before the call, and a destination from the box.
        let other: &[u8] = &[0x41, 0xb8, 0, 8, 0, 0]; // mov r8d, 0x800
        assert_eq!(check(&[LENGTH, BUFFER, TO_BUFFER, SOURCE, other], &[RELEASE, CALL]), None);
        let inside: &[u8] = &[0x48, 0x8d, 0x4f, 8]; // lea rcx, [rdi + 8]
        assert_eq!(check(&[LENGTH, inside, SOURCE], &[RELEASE, CALL]), None);
        // The box's register given another value on the way to the release.
        let replaced: &[u8] = &[0x48, 0x89, 0xc7]; // mov rdi, rax
        assert_eq!(check(&[LENGTH, BUFFER, TO_BUFFER, SOURCE, replaced], &[RELEASE, CALL]), None);
        assert_eq!(check(&[LENGTH, BUFFER, TO_BUFFER, SOURCE], &[replaced, RELEASE, CALL]), None);
        // The release is the next call, with no branch before it.
        assert_eq!(check(&[LENGTH, BUFFER, TO_BUFFER, SOURCE], &[CALL, RELEASE, CALL]), None);
        assert_eq!(check(&[LENGTH, BUFFER, TO_BUFFER, SOURCE], &[&[0x74, 0], RELEASE, CALL]), None);
    }

    #[test]
    fn equivalent_constructors_must_call_the_same_functions() {
        let block = |ip: usize, delta: i32| {
            let mut bytes = vec![0x74, 5, 0xe8]; // jump over call
            bytes.extend_from_slice(&delta.to_le_bytes());
            bytes.push(0xc3);
            code::instructions(&bytes, ip).collect::<Vec<_>>()
        };
        let first = block(0x1000, 0x2000);
        assert!(same_constructor(&first, &block(0x2000, 0x1000)));
        assert!(!same_constructor(&first, &block(0x2000, 0x2000)));
    }

    fn key(message: u64) -> Key {
        Key {
            channel: 1,
            message,
            author: 2,
            digest: [0; 32],
        }
    }

    fn built(source: usize, arc: usize, drawn: Instant) -> Built {
        Built { source, pin: None, arc_msg: arc, arc_prep: arc + 1, drawn }
    }

    #[test]
    fn reactions_rebuild_the_native_row_without_reopening_the_envelope() {
        let mut cache = Cache::default();
        let key = key(30);
        let projection = parse_projection(r#"{
            "text":"hi 👋", "row_only":true, "replace_attachments":true,
            "attachments":[{"filename":"hello.ogg"}], "flags":8192
        }"#).unwrap();
        let embed = serde_json::json!({"type":"link","url":"https://example.org/a","title":"A"});
        let payload = row_payload(7, key, &projection, std::slice::from_ref(&embed));
        let json = payload.json.as_ptr();
        let start = Instant::now();
        cache.insert(key, Entry::Ready { payload, built: vec![built(10, 40, start)] });
        cache.refreshing.insert(key, 77);
        // Drawing another frame keeps the row; a different envelope, or a
        // stale plugin generation, has none.
        let later = start + Duration::from_secs(60);
        assert_eq!(cache.built(key, 7, 10, later), Some((40, 41)));
        assert_eq!(cache.built(Key { digest: [8; 32], ..key }, 7, 10, later), None);
        assert_eq!(cache.built(key, 6, 10, later), None);

        let mut now = later;
        for (source, arc) in [(11, 50), (12, 60)] {
            // Phoenix replaced the message for an add or removal: built again
            // from the new one, with the same plugin output.
            now += 2 * BUILT_KEPT;
            assert_eq!(cache.built(key, 7, source, now), None);
            let Some(Entry::Ready { payload, .. }) = cache.entries.get(&key) else { panic!("the row is gone") };
            assert_eq!(payload.json.as_ptr(), json);
            let copy = payload.copy();
            assert_ne!(copy.json.as_ptr(), json);
            assert!(copy.json.contains("hello.ogg") && copy.json.contains("hi 👋") && copy.json.contains("example.org/a"));
            let plain = copy.without_embeds.as_deref().expect("the row without its previews too");
            assert!(plain.contains("hi 👋") && !plain.contains("example.org/a"));
            assert_ne!(Some(plain.as_ptr()), payload.without_embeds.as_deref().map(|json| json.as_ptr()));
            assert!(copy.replace_attachments && copy.replace_embeds);
            assert_eq!((copy.generation, copy.flags), (7, 8192));
            assert!(!cache.add_built(key, 6, json, built(source, arc, now)), "another generation");
            assert!(!cache.add_built(key, 7, copy.json.as_ptr(), built(source, arc, now)), "another payload");
            assert!(cache.add_built(key, 7, json, built(source, arc, now)));
            assert_eq!(cache.built(key, 7, source, now), Some((arc, arc + 1)));
            // The plugin's file refresh still counts.
            assert!(cache.live(key, 77, true));
        }
        // The messages Phoenix replaced are drawn no more and were dropped.
        let Some(Entry::Ready { built: rows, .. }) = cache.entries.get(&key) else { panic!("the row is gone") };
        assert_eq!(rows.iter().map(|row| row.source).collect::<Vec<_>>(), [12]);
        assert_eq!(cache.built(key, 7, 10, now), None);
        assert_eq!(cache.built(key, 7, 11, now), None);
    }

    #[test]
    fn two_views_of_one_message_keep_their_own_rows() {
        let mut cache = Cache::default();
        let key = key(32);
        let parsed = parse_projection(r#"{"text":"pinned","row_only":true}"#).unwrap();
        let payload = row_payload(7, key, &parsed, &[]);
        let json = payload.json.as_ptr();
        let start = Instant::now();
        cache.insert(key, Entry::Ready { payload, built: vec![built(10, 40, start)] });
        // The conversation draws its copy, another view its own: each is built
        // once and then drawn frame after frame without being built again.
        assert!(cache.add_built(key, 7, json, built(20, 50, start)));
        for frame in 1..100u64 {
            let now = start + Duration::from_millis(16 * frame);
            assert_eq!(cache.built(key, 7, 10, now), Some((40, 41)));
            assert_eq!(cache.built(key, 7, 20, now), Some((50, 51)));
        }
        // Closed: the newest row stays; the other is built
        // again once it has not been drawn for a while.
        let idle = start + Duration::from_millis(1600) + BUILT_KEPT + Duration::from_millis(1);
        assert_eq!(cache.built(key, 7, 10, idle), None);
        assert_eq!(cache.built(key, 7, 20, idle), Some((50, 51)));
        // However many copies there are, a few rows are kept.
        for source in 30..40 {
            assert!(cache.add_built(key, 7, json, built(source, source, idle)));
        }
        let Some(Entry::Ready { built: rows, .. }) = cache.entries.get(&key) else { panic!("the row is gone") };
        assert_eq!(rows.len(), MOST_BUILT);
        assert_eq!(rows.last().map(|row| row.source), Some(39));
        // The media viewer gets the row built from the message it was
        // given, or else the newest.
        assert_eq!(viewed(rows, 38).map(|row| row.arc_msg), Some(38));
        assert_eq!(viewed(rows, 10).map(|row| row.arc_msg), Some(39));
        assert!(viewed(&[], 10).is_none());
    }

    #[test]
    fn a_local_reaction_updates_a_row_even_if_the_source_address_does_not_change() {
        let mut cache = Cache::default();
        let key = key(34);
        let parsed = parse_projection(r#"{"text":"caption","row_only":true}"#).unwrap();
        let payload = row_payload(7, key, &parsed, &[]);
        let json = payload.json.as_ptr();
        let source = 0x12340;
        let now = Instant::now();
        cache.insert(key, Entry::Ready { payload, built: vec![built(source, 40, now), built(0x56780, 50, now)] });
        cache.insert(Key { message: 35, ..key }, Entry::Native { generation: 7 });
        cache.refreshing.insert(key, 77);
        assert!(!cache.mark_reaction(9, 34));
        assert!(!cache.mark_reaction(1, 35));
        assert!(!cache.mark_reaction(1, 36));
        assert!(cache.mark_reaction(1, 34));
        // Marked once: more changes before the next frame redraw nothing more.
        assert!(!cache.mark_reaction(1, 34));
        // Every view builds its row again, even from the same message. Until
        // then the media viewer keeps one.
        assert_eq!(cache.built(key, 7, source, now), None);
        assert_eq!(cache.built(key, 7, 0x56780, now), None);
        assert_eq!(cache.built(key, 7, 0, now), None);
        let Some(Entry::Ready { built: rows, .. }) = cache.entries.get(&key) else { panic!("the row is gone") };
        assert_eq!(viewed(rows, source).map(|row| row.arc_msg), Some(50));
        assert!(cache.add_built(key, 7, json, built(source, 60, now)));
        assert_eq!(cache.built(key, 7, source, now), Some((60, 61)));
        let Some(Entry::Ready { built: rows, .. }) = cache.entries.get(&key) else { panic!("the row is gone") };
        assert_eq!(rows.len(), 1, "marked rows are dropped");
        assert!(cache.live(key, 77, true));
        assert!(cache.mark_reaction(1, 34));
    }

    #[test]
    fn a_file_refresh_wins_a_race_with_building_a_row() {
        let mut cache = Cache::default();
        let key = key(31);
        cache.refreshing.insert(key, 55);
        let rebuilding = cache.begin(key, 7);
        assert!(cache.live(key, 55, true));
        assert!(!cache.refreshed(key, 7));
        let ready = parse_projection(r#"{"text":"opened","row_only":true}"#).unwrap();
        cache.refreshing.remove(&key);
        cache.insert(key, Entry::ReadyJson(row_payload(7, key, &ready, &[])));
        assert!(!cache.pending(key, rebuilding));
        assert!(cache.refreshed(key, 7));
        assert!(!cache.refreshed(key, 8));

        // Building a row again for a reaction: the refresh's payload is
        // drawn, not the row built from the old one.
        let Some(Entry::ReadyJson(old)) = cache.entries.remove(&key) else { panic!("not ready") };
        let json = old.json.as_ptr();
        cache.insert(key, Entry::Ready { payload: old, built: vec![built(10, 40, Instant::now())] });
        let fresh = row_payload(7, key, &ready, &[]);
        cache.insert(key, Entry::ReadyJson(fresh));
        assert!(!cache.add_built(key, 7, json, built(11, 50, Instant::now())));
        assert!(cache.refreshed(key, 7));
        cache.entries.clear();
        assert!(!cache.refreshed(key, 7));
        assert!(!cache.add_built(key, 7, json, built(11, 50, Instant::now())));
    }

    #[test]
    fn full_cache_drops_least_recently_drawn_and_keeps_pending() {
        let mut cache = Cache::default();
        cache.begin(key(0), 1);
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
    fn a_rebuilt_row_tracks_which_message_supplied_its_reactions() {
        let original = TestMessage::new();
        let reacted = TestMessage::new();
        let row = original.rebuilt();
        assert!(row.matches(original.ptr()));
        assert!(!row.matches(reacted.ptr()));
        let row = reacted.rebuilt();
        assert!(row.matches(reacted.ptr()));
        assert!(!row.matches(original.ptr()));
    }

    #[test]
    fn a_rebuilt_row_keeps_its_source_s_memory_so_no_other_message_takes_its_address() {
        let message = TestMessage::new();
        let row = message.rebuilt();
        assert_eq!(message.weak(), 2);
        // Phoenix still holds the message: the reference is given back.
        drop(row);
        assert_eq!(message.weak(), 1);
        // Phoenix dropped the message while the row was kept: its memory
        // stays held, as only Phoenix could free it.
        let row = message.rebuilt();
        message.drop_last();
        assert_eq!(message.weak(), 1);
        drop(row);
        assert_eq!(message.weak(), 1);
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
        // What a row-only message is quoted as, when it says.
        assert_eq!(row.quote, None);
        let quoted = parse_projection(r#"{"text":"hi, and a photo","row_only":true,"quote":"hi"}"#).unwrap();
        assert_eq!(quoted.quote.as_deref(), Some("hi"));
        let long = format!(r#"{{"text":"hi","row_only":true,"quote":"{}"}}"#, "a".repeat(MAX_PROJECTED_TEXT + 1));
        assert!(parse_projection(&long).is_none());
    }

    #[test]
    fn invalidation_discards_work_even_when_the_same_row_is_queued_again() {
        let mut cache = Cache::default();
        let old = cache.begin(key(1), 7);
        assert!(cache.pending(key(1), old));
        assert!(!cache.pending(Key { channel: 4, ..key(1) }, old));
        cache.entries.clear();
        assert!(!cache.pending(key(1), old));
        let new = cache.begin(key(1), 7);
        assert!(!cache.pending(key(1), old));
        assert!(cache.pending(key(1), new));
        let edit = Key { digest: [1; 32], ..key(1) };
        let edited = cache.begin(edit, 7);
        assert!(!cache.pending(key(1), new));
        assert!(cache.pending(edit, edited));
    }

    #[test]
    fn private_rows_keep_captions_and_media_without_creating_link_previews() {
        let proj = parse_projection(r#"{
            "text":"https://example.org/private", "row_only":true,
            "embed_urls":["https://example.org/also-private"],
            "attachments":[{"filename":"voice.ogg"}], "replace_attachments":true, "flags":8192
        }"#).unwrap();
        assert!(preview_urls(&proj).is_empty());
        let payload = row_payload(1, key(9), &proj, &[]);
        let json: Value = serde_json::from_str(&payload.json).unwrap();
        assert_eq!(json["content"], "https://example.org/private");
        assert_eq!(json["attachments"][0]["filename"], "voice.ogg");
        assert_eq!(json["embeds"], serde_json::json!([]));
        assert!(!payload.json.contains("also-private"));
        assert!(payload.replace_attachments && !payload.replace_embeds);
        assert!(payload.without_embeds.is_none());
        assert_eq!(payload.flags, 8192);
    }

    #[test]
    fn a_row_whose_account_wants_previews_shows_those_of_its_own_links() {
        let proj = parse_projection(r#"{
            "text":"see https://example.org/a and `https://example.org/code`", "row_only":true,
            "embed_urls":["https://example.org/not-in-the-text"], "link_previews":true
        }"#).unwrap();
        assert_eq!(preview_urls(&proj), vec!["https://example.org/a".to_owned()]);
        let embed = serde_json::json!({"type":"link","url":"https://example.org/a","title":"A"});
        let payload = row_payload(1, key(9), &proj, std::slice::from_ref(&embed));
        let json: Value = serde_json::from_str(&payload.json).unwrap();
        assert_eq!(json["embeds"], serde_json::json!([embed]));
        assert!(payload.replace_embeds);
        // Drawn without its previews if Phoenix cannot read them.
        let plain: Value = serde_json::from_str(payload.without_embeds.as_deref().unwrap()).unwrap();
        assert_eq!(plain["embeds"], serde_json::json!([]));
        assert_eq!(plain["content"], json["content"]);
    }

    #[test]
    fn previews_join_the_row_as_it_is_without_asking_its_plugin_again() {
        let proj = parse_projection(r#"{
            "text":"see https://example.org/a", "row_only":true, "link_previews":true, "replace_attachments":true,
            "attachments":[{"filename":"opened.png","url":"http://127.0.0.1:1/t/1/9/0/opened.png"}]
        }"#).unwrap();
        let links = vec!["https://example.org/a".to_owned()];
        let embeds = [serde_json::json!({"type":"link","url":"https://example.org/a","title":"A"})];
        let mut cache = Cache::default();
        cache.insert(key(9), Entry::ReadyJson(row_payload(7, key(9), &proj, &[])));
        cache.insert(key(10), Entry::ReadyJson(row_payload(7, key(10), &proj, &[])));
        // Another message, other links: nothing changes.
        assert_eq!(cache.add_embeds(1, 11, &links, &embeds), (false, false));
        assert_eq!(cache.add_embeds(1, 9, &["https://example.org/b".to_owned()], &embeds), (false, false));
        assert_eq!(cache.add_embeds(1, 9, &links, &embeds), (true, false));
        let Some(Entry::ReadyJson(payload)) = cache.entries.get(&key(9)) else { panic!("not ready") };
        let json: Value = serde_json::from_str(&payload.json).unwrap();
        assert_eq!(json["embeds"], serde_json::json!(embeds));
        assert_eq!(json["attachments"][0]["filename"], "opened.png", "its opened files stay");
        assert_eq!((payload.generation, payload.replace_attachments, payload.replace_embeds), (7, true, true));
        let plain: Value = serde_json::from_str(payload.without_embeds.as_deref().unwrap()).unwrap();
        assert_eq!(plain["embeds"], serde_json::json!([]));
        assert!(cache.stale.is_empty() && cache.refreshing.is_empty());
        assert_eq!(cache.rebuild_once, HashSet::from([9]));
        // Once is enough.
        assert_eq!(cache.add_embeds(1, 9, &links, &embeds), (false, false));
        // A row Phoenix draws itself has no payload to add them to.
        cache.insert(key(12), Entry::Native { generation: 7 });
        assert_eq!(cache.add_embeds(1, 12, &links, &embeds), (false, true));
        // Nor has one whose row is being built from it at this moment.
        cache.begin(key(13), 7);
        assert_eq!(cache.add_embeds(1, 13, &links, &embeds), (false, true));
    }

    #[test]
    fn evicted_files_take_their_rows_and_running_projections_with_them() {
        let mut cache = Cache::default();
        for message in 1..=3 {
            cache.insert(key(message), Entry::Native { generation: 1 });
            cache.stale.insert(key(message));
            cache.refreshing.insert(key(message), message);
        }
        cache.evict(&HashSet::from([1, 2]));
        assert!(!cache.live(key(1), 1, true));
        assert_eq!(cache.rebuild_once, HashSet::from([1, 2]));
        assert_eq!((cache.stale.len(), cache.used.len()), (1, 1));
        assert!(cache.entries.contains_key(&key(3)) && cache.live(key(3), 3, true));
    }

    #[test]
    fn a_row_asked_about_while_it_is_projected_again_waits_its_turn() {
        let mut cache = Cache::default();
        cache.insert(key(3), Entry::Native { generation: 1 });
        cache.refreshing.insert(key(3), 40);
        cache.stale.insert(key(3));
        cache.refresh_if_stale(key(3), 1, b"PCEM3:x");
        assert!(cache.live(key(3), 40, true), "the running projection counts");
        assert!(cache.stale.contains(&key(3)), "and the row is asked about again after it");
    }

    #[test]
    fn a_row_menu_takes_only_items_a_menu_can_show() {
        let shown = parse_projection(r#"{"text":"k","menu":[{"id":"verify-key:1","label":"Verify key"}]}"#).unwrap();
        assert_eq!(shown.menu, vec![RowItem { id: "verify-key:1".into(), label: "Verify key".into() }]);
        assert!(parse_projection(r#"{"text":"k","menu":[{"id":"has space","label":"x"}]}"#).is_none());
        assert!(parse_projection(r#"{"text":"k","menu":[{"id":"a","label":""}]}"#).is_none());
        let five = (0..5).map(|n| format!(r#"{{"id":"i{n}","label":"L"}}"#)).collect::<Vec<_>>().join(",");
        assert!(parse_projection(&format!(r#"{{"text":"k","menu":[{five}]}}"#)).is_none());
        set_row_extras(77, 88, 5, RowExtras { items: shown.menu.clone(), tone: None });
        assert!(has_row_items());
        set_row_extras(77, 88, 5, RowExtras::default());
        assert!(!ROW_EXTRAS.lock().unwrap().0.contains_key(&(77, 88)));
    }

    #[test]
    fn a_tone_is_one_of_three_and_tints_with_its_bar() {
        let toned = parse_projection(r#"{"text":"k","tone":"secure"}"#).unwrap();
        assert_eq!(toned.tone, Some(Tone::Secure));
        assert!(parse_projection(r#"{"text":"k","tone":"loud"}"#).is_none(), "an unknown tone");
        assert_eq!(parse_projection(r#"{"text":"k"}"#).unwrap().tone, None);
        let (bar, tint) = Tone::Danger.colours();
        assert_eq!(bar & 0xff, 0xff);
        assert_eq!(tint & !0xff, bar & !0xff);
        assert_eq!(tint & 0xff, 0x12, "7%");
    }

    #[test]
    fn envelopes_and_key_announcements_are_projected() {
        assert!(looks_like_pcem(b"PCEM3:abc"));
        assert!(looks_like_pcem(b"PCEK1:abc"));
        assert!(!looks_like_pcem(b"PCEX1:abc"));
        assert!(!looks_like_pcem(b"hello"));
    }

    #[test]
    fn a_row_asked_about_again_keeps_its_projection_until_the_next() {
        let mut cache = Cache::default();
        cache.insert(key(3), Entry::Native { generation: 1 });
        cache.stale.insert(key(3));
        cache.refresh_if_stale(key(3), 1, b"PCEM3:x");
        assert!(matches!(cache.entries.get(&key(3)), Some(Entry::Native { .. })), "still shown");
        let ticket = *cache.refreshing.get(&key(3)).expect("projecting again");
        assert!(cache.live(key(3), ticket, true));
        assert!(!cache.live(key(3), ticket, false), "not a pending row");
        // Asked once: drawing it again starts nothing more.
        cache.refresh_if_stale(key(3), 1, b"PCEM3:x");
        assert_eq!(cache.refreshing.get(&key(3)), Some(&ticket));
    }

    #[test]
    fn a_row_that_is_one_accounts_view_is_made_again_for_another() {
        let json = |account: &str| format!(r#"{{"text":"k","row_only":true{account}}}"#);
        let entry = |raw: &str| {
            Entry::ReadyJson(row_payload(1, key(1), &parse_projection(raw).unwrap(), &[]))
        };
        let mut cache = Cache::default();
        cache.insert(key(1), entry(&json(r#","account":"7""#)));
        cache.insert(key(2), entry(&json("")));
        cache.insert(key(3), Entry::Skip { generation: 1, until: Instant::now() + RETRY_SKIP_TTL });
        cache.insert(key(4), entry(&json(r#","account":"8""#)));
        // Account 8 is switched to: its own view stays, and so does what
        // reads the same to both.
        assert!(cache.account_shown(8));
        assert_eq!(cache.stale, HashSet::from([key(1)]));
        assert!(!cache.entries.contains_key(&key(3)), "a row nobody could open is asked about again");
        assert_eq!(cache.entries.len(), 3, "each keeps what it shows meanwhile");
        cache.refresh_if_stale(key(1), 1, b"PCEK1:x");
        assert!(cache.refreshing.contains_key(&key(1)));
        // Made for 7 while 8 was being switched to.
        cache.projected_for(key(5), Some(7));
        cache.projected_for(key(6), Some(8));
        cache.projected_for(key(2), None);
        assert_eq!(cache.stale, HashSet::from([key(5)]));
        // Back to 7: only 8's view is made again.
        cache.stale.clear();
        assert!(cache.account_shown(7));
        assert_eq!(cache.stale, HashSet::from([key(4)]));
        // Previews added to a row keep whose view it is.
        let Some(Entry::ReadyJson(payload)) = cache.entries.get(&key(4)) else { panic!("kept") };
        assert_eq!(payload.with_embeds(&[serde_json::json!({})]).unwrap().account, Some(8));
    }

    #[test]
    fn an_oversized_projection_is_refused() {
        let fits = serde_json::json!({ "text": "a".repeat(MAX_PROJECTED_TEXT) }).to_string();
        assert!(parse_projection(&fits).is_some());
        let over = serde_json::json!({ "text": "a".repeat(MAX_PROJECTED_TEXT + 1) }).to_string();
        assert!(parse_projection(&over).is_none());
    }
}
