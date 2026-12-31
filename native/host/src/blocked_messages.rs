//! Native blocked/ignored message filtering and notification suppression,
//! controlled by plugins through `protoncord.blocked_messages`.
//!
//! All hooks are installed at startup and pass straight through (a single
//! atomic load) until a plugin configures an active filter, so turning the
//! plugin on or off or changing settings applies live without a restart.

use crate::{code, settings, sites::Site, window};
use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use protoncord_phoenix_api::{
    BLOCKED_ACTIVE, BLOCKED_ALLOW_AUTOMOD, BLOCKED_DEFAULT_HIDE, BLOCKED_DISABLE_NOTIFICATIONS,
    BLOCKED_HIDE_IGNORED, BLOCKED_HIDE_REPLIES,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    ffi::c_void,
    sync::{
        Arc, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

/// Maximum override user IDs accepted per plugin configuration.
pub(crate) const MAX_OVERRIDE_USERS: usize = 4096;

/// Experiment checked once per timeline build right before iterating the
/// channel's message deque. Until 2.0.101652 the check loads the name
/// itself; from 2.0.101989 it loads the experiment's static descriptor,
/// which holds the name (see [`EXPERIMENT_NAME`]).
pub(crate) const SPAM_REDACTION_ANCHOR: &[u8] = b"2021-12_inferno_spam_redaction";
/// Where an experiment's static descriptor keeps its name, as a `&str`
/// (pointer, then length), from 2.0.101989. The descriptor goes on with the
/// experiment's title, description and buckets.
const EXPERIMENT_NAME: usize = 0x10;
/// Placeholder loaded by `prepare_timeline_row` (the other caller of the
/// spam-redaction check, distinct from `build_timeline_items`).
pub(crate) const NOT_LOADED_ANCHOR: &[u8] = b"Message could not be loaded";
/// The name of that placeholder's kind, which `prepare_timeline_row` loads
/// instead of its text from 2.0.101652 (beside `deleted` and
/// `placeholder`).
pub(crate) const NOT_LOADED_KIND_ANCHOR: &[u8] = b"not_loaded";
/// Anchor inside `receiveMessage` (`MESSAGE_CREATE` handler).
pub(crate) const RECEIVE_MESSAGE_ANCHOR: &[u8] = b"receiveMessage";
/// Distinguishes push-replay from `receiveMessage`.
pub(crate) const RELATIONSHIP_ADD_ANCHOR: &[u8] = b"RELATIONSHIP_ADD";
/// Anchor inside the user popout builder, which calls `relationship_type` and
/// `is_user_ignored` back-to-back. 2.0.101989 moved the user menus to a new
/// crate and the builders loading it no longer ask about relationships.
pub(crate) const USER_POPOUT_ANCHOR: &[u8] = b"ProfilePROFILEMessageUSER_POPOUT_MESSAGE";
/// Anchor inside a user profile's overflow menu, which offers to block or
/// ignore the user and so calls `relationship_type` and `is_user_ignored`
/// back-to-back too (in 2.0.101652 and 2.0.101989 alike).
pub(crate) const USER_OVERFLOW_ANCHOR: &[u8] = b"[STAFF] Test Profile Report";
/// Anchor inside `User`'s serializer, used to confirm the `User.bot` offset.
pub(crate) const USER_SERIALIZE_ANCHOR: &[u8] = b"Useridusernamediscriminator";
/// Field name run starting at `bot` inside `User`'s serializer.
pub(crate) const USER_BOT_ANCHOR: &[u8] = b"botsystempublic_flags";
/// A sound name the notification sound dispatcher loads (the sound
/// settings page loads it too).
pub(crate) const SOUND_MESSAGE_ANCHOR: &[u8] = b"message3";
/// The reply header above a chat message loads both of these; the other
/// reply previews (channel list, notifications) load only the first.
pub(crate) const REPLY_BLOCKED_ANCHOR: &[u8] = b"REPLY_QUOTE_MESSAGE_BLOCKED";
pub(crate) const REPLY_NOT_LOADED_ANCHOR: &[u8] = b"REPLY_QUOTE_MESSAGE_NOT_LOADED";

/// Message type of a reply.
const MSG_TYPE_REPLY: u8 = 19; // 0x13
/// The most bytes a reply header can be: the message row copies the
/// builder's output whole (0xe8 bytes until 2.0.100863, 0x128 since
/// 2.0.101321). Only its first word, the row's "no header" mark, matters.
const MOST_REPLY_HEADER: u64 = 0x1000;

/// Message type constants from Discord's protocol.
const MSG_TYPE_THREAD_STARTER: u8 = 21; // 0x15
const MSG_TYPE_AUTOMOD: u8 = 24; // 0x18

/// Relationship type value for a blocked user in Phoenix's `Relationship`.
const RELATIONSHIP_BLOCKED: u8 = 2;

/// `ArcInner<T>` header size (`strong: AtomicUsize`, `weak: AtomicUsize`).
const ARC_INNER_HEADER: usize = 0x10;

/// Verified field offsets inside Phoenix's `Message`, `ArcInner<User>`,
/// `Interaction`, `InteractionMetadata`, and `MessageReference`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MessageLayout {
    msg_author: usize,
    msg_reference: usize,
    /// `None`: direct `Option<Box<Message>>` pointer at `msg_referenced_msg`.
    /// `Some(tag_off)`: tagged enum at `tag_off` where `tag == 1` stores `Box<Message>` at `msg_referenced_msg`.
    msg_referenced_tag: Option<usize>,
    msg_referenced_msg: usize,
    msg_interaction: usize,
    msg_interaction_meta: usize,
    /// `Some(off)`: `u8` reference type directly on `Message` (`0` = Default/Reply).
    /// `None`: `Option<MessageReferenceType>` inside `MessageReference` (`+0x60 == 1 && +0x61 != 0` = Forward).
    msg_reference_type: Option<usize>,
    msg_kind: usize,
    msg_id: usize,
    msg_channel: usize,
    /// `size_of::<Message>()`.
    msg_size: usize,
    /// `Arc<Message>` inside the message row's `this` (see projection.rs).
    arc_user_id: usize,
    interaction_user_id: usize,
}

/// Layout in Phoenix 0.1.0.2498 (`sizeof(Message) == 0x2a0`).
const LAYOUT_V1: MessageLayout = MessageLayout {
    msg_author: 0x1c0,
    msg_reference: 0x208,
    msg_referenced_tag: None,
    msg_referenced_msg: 0x210,
    msg_interaction: 0x238,
    msg_interaction_meta: 0x270,
    msg_reference_type: Some(0x29b),
    msg_kind: 0x29d,
    msg_id: 0x1d8,
    msg_channel: 0x1e0,
    msg_size: 0x2a0,
    arc_user_id: 0x50,
    interaction_user_id: 0x40,
};

/// Layout in Phoenix 2.0.100863 (`sizeof(Message) == 0x2b0`).
const LAYOUT_V2: MessageLayout = MessageLayout {
    msg_author: 0x1d0,
    msg_reference: 0x218,
    msg_referenced_tag: Some(0x60),
    msg_referenced_msg: 0x68,
    msg_interaction: 0x240,
    msg_interaction_meta: 0x280,
    msg_reference_type: None,
    msg_kind: 0x2ab,
    msg_id: 0x1e8,
    msg_channel: 0x1f0,
    msg_size: 0x2b0,
    arc_user_id: 0x38,
    interaction_user_id: 0x28,
};

const KNOWN_LAYOUTS: [MessageLayout; 2] = [LAYOUT_V1, LAYOUT_V2];

const OFF_REF_TYPE_OPT_TAG: usize = 0x60;
const OFF_REF_TYPE_OPT_VAL: usize = 0x61;

const OFF_META_USER1_FLAG: usize = 0x00;
const OFF_META_USER1_ID: usize = 0x08;
const OFF_META_USER2_FLAG: usize = 0x10;
const OFF_META_USER2_ID: usize = 0x18;

const OFF_REF_MSG_TAG: usize = 0x00;
const OFF_REF_MSG_ID: usize = 0x08;
const OFF_REF_CHAN_TAG: usize = 0x10;
const OFF_REF_CHAN_ID: usize = 0x18;

#[repr(C)]
#[derive(Clone, Copy)]
struct MessageSlices {
    first_start: *const [usize; 2],
    first_end: *const [usize; 2],
    second_start: *const [usize; 2],
    second_end: *const [usize; 2],
}

type BuildTimelineFn = unsafe extern "C" fn(
    *mut c_void,
    *const c_void,
    *const c_void,
    *const c_void,
    *const c_void,
    usize,
    *const c_void,
) -> *mut c_void;
type SpamRedactionFn = unsafe extern "C" fn(*const c_void, u64) -> u8;
type AsSlicesFn = unsafe extern "C" fn(*mut MessageSlices, *const c_void) -> *mut MessageSlices;
type TimelineTickFn = unsafe extern "C" fn(*mut c_void, *const c_void, u8);
type RelationshipTypeFn = unsafe extern "C" fn(*const c_void, u64) -> u8;
type IsUserIgnoredFn = unsafe extern "C" fn(*const c_void, u64) -> u8;
type GetMessageFn = unsafe extern "C" fn(*const c_void, u64, u64) -> *const u8;
/// Returns whether it counted the message as unread, which its caller goes
/// on to act on.
type UpdateReadStateFn = unsafe extern "C" fn(*mut c_void, *const u8, u8) -> u8;
type UpdateLastMsgFn = unsafe extern "C" fn(*mut c_void, *const u8);
/// Returns whether it changed what is unread, which its caller goes on to
/// say.
type UpdateDmUnreadFn = unsafe extern "C" fn(*mut c_void, *const u8) -> u8;
type ShouldNotifyFn = unsafe extern "C" fn(*const c_void, *const u8) -> u8;
type ShouldSoundFn = unsafe extern "C" fn(*const c_void, *const u8, usize, u64) -> u8;
/// `fn(&mut GroupState, &Message, day, status: u8, _: u8, _: u8) -> bool`:
/// whether the message starts a new group of messages. The state keeps the
/// group's first message at `+0`.
type GroupStepFn = unsafe extern "C" fn(*mut usize, *const u8, usize, usize, usize, usize) -> u8;

struct Hooks {
    build_timeline: BuildTimelineFn,
    spam_redaction: SpamRedactionFn,
    as_slices: AsSlicesFn,
    timeline_tick: TimelineTickFn,
    relationship_type: RelationshipTypeFn,
    is_user_ignored: IsUserIgnoredFn,
    get_message: GetMessageFn,
    update_read_state: UpdateReadStateFn,
    update_last_msg: UpdateLastMsgFn,
    /// Absent where the build no longer has it as `fn(store, &Message)`
    /// (2.0.101321 reworked it to take a channel's ID).
    update_dm_unread: Option<UpdateDmUnreadFn>,
    should_notify: ShouldNotifyFn,
    should_sound: ShouldSoundFn,
    arc_user_bot_offset: usize,
    layout: MessageLayout,
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// The reply header builder's trampoline, and the return address of the
/// message row's call to it. Read by `reply_quote_entry`'s assembly.
static REPLY_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static REPLY_RETURN: AtomicUsize = AtomicUsize::new(0);
/// Where the builder's store argument is above its return address, in
/// bytes. Read by `reply_quote_entry`'s assembly.
static REPLY_STORE: AtomicUsize = AtomicUsize::new(0);
static REPLY_STATUS: OnceLock<Result<(), String>> = OnceLock::new();
/// The grouping step's trampoline, and whether it was hooked.
static GROUP_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static GROUP_STATUS: OnceLock<Result<(), String>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    also_hide_ignored: bool,
    disable_notifications: bool,
    allow_automod: bool,
    hide_blocked_replies: bool,
    default_hide_users: bool,
    override_users: HashSet<u64>,
}

impl Config {
    fn from_flags(flags: u32, overrides: &[u64]) -> Self {
        Self {
            also_hide_ignored: flags & BLOCKED_HIDE_IGNORED != 0,
            disable_notifications: flags & BLOCKED_DISABLE_NOTIFICATIONS != 0,
            allow_automod: flags & BLOCKED_ALLOW_AUTOMOD != 0,
            hide_blocked_replies: flags & BLOCKED_HIDE_REPLIES != 0,
            default_hide_users: flags & BLOCKED_DEFAULT_HIDE != 0,
            override_users: overrides.iter().copied().collect(),
        }
    }

    fn merge<'a>(configs: impl Iterator<Item = &'a Self>) -> Option<Self> {
        let mut iter = configs.peekable();
        let first = iter.next()?.clone();
        Some(iter.fold(first, |mut acc, cfg| {
            acc.also_hide_ignored |= cfg.also_hide_ignored;
            acc.disable_notifications |= cfg.disable_notifications;
            acc.allow_automod &= cfg.allow_automod;
            acc.hide_blocked_replies |= cfg.hide_blocked_replies;
            acc.default_hide_users |= cfg.default_hide_users;
            acc.override_users.extend(cfg.override_users.iter().copied());
            acc
        }))
    }
}

/// Fast-path atomic gate: zero locks when no plugin is filtering.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Monotonic counter incremented whenever the effective config changes, so
/// open `TimelineSelector` instances force a single rebuild on their next tick.
static CONFIG_EPOCH: AtomicU64 = AtomicU64::new(0);
static ACTIVE_CONFIG: RwLock<Option<Arc<Config>>> = RwLock::new(None);
static OWNERS: Mutex<BTreeMap<u64, Config>> = Mutex::new(BTreeMap::new());
static SEEN_EPOCHS: Mutex<BTreeMap<usize, u64>> = Mutex::new(BTreeMap::new());

struct TimelineCtx {
    store: *const c_void,
    armed: bool,
    filtered: Vec<[usize; 2]>,
}

thread_local! {
    static TIMELINE_CTX: RefCell<Option<TimelineCtx>> = const { RefCell::new(None) };
}

pub(crate) struct Sites {
    pub(crate) spam_redaction: Site,
    pub(crate) build_timeline: Site,
    pub(crate) as_slices: Site,
    pub(crate) timeline_tick: Site,
    pub(crate) prepare_row: Site,
    pub(crate) rel_type: Site,
    pub(crate) is_ignored: Site,
    pub(crate) update_read_state: Site,
    pub(crate) update_last_msg: Site,
    pub(crate) update_dm_unread: Site,
    pub(crate) should_notify: Site,
    pub(crate) should_sound: Site,
    pub(crate) user_serialize: Site,
    pub(crate) reply_quote: Site,
    pub(crate) reply_call: Site,
}

fn unique(candidates: impl IntoIterator<Item = usize>, what: &str) -> Site {
    let mut list: Vec<usize> = candidates.into_iter().collect();
    list.sort_unstable();
    list.dedup();
    match list.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!("{what} was not found")),
        _ => Err(format!("{what} had {} candidates", list.len())),
    }
}

fn caller_functions(image: &Image, target: usize) -> Vec<usize> {
    let mut callers: Vec<usize> = image
        .call_references(&[target])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    callers
}

/// Whether `descriptor` is an experiment's static descriptor named `name`
/// (see [`EXPERIMENT_NAME`]).
fn names_experiment(image: &Image, descriptor: usize, name: &[u8]) -> bool {
    let field = descriptor + EXPERIMENT_NAME;
    image.read_usize(field + 8) == Some(name.len())
        && image
            .read_usize(field)
            .is_some_and(|text| image.read(text, name.len()) == Some(name))
}

/// The first `lea` in the function starting at `function` of the experiment
/// `name`: of the name itself, as until 2.0.101652, or of its descriptor, as
/// from 2.0.101989.
fn loads_experiment(image: &Image, function: usize, name: &[u8]) -> Option<usize> {
    code::function_loads(image, function)?
        .into_iter()
        .find(|&(_, target)| {
            image.read(target, name.len()) == Some(name) || names_experiment(image, target, name)
        })
        .map(|(site, _)| site)
}

/// The functions that check the experiment `name`: those loading the name
/// (until 2.0.101652) and those loading a descriptor that holds it (from
/// 2.0.101989).
fn experiment_checks(anchors: &settings::Anchors, name: &[u8]) -> Vec<usize> {
    let image = anchors.image;
    let descriptors: Vec<usize> = image
        .find_data(name)
        .into_iter()
        .flat_map(|text| image.find_data(&(text as u64).to_le_bytes()))
        .filter_map(|field| field.checked_sub(EXPERIMENT_NAME))
        .filter(|&descriptor| names_experiment(image, descriptor, name))
        .collect();
    let mut functions = anchors.functions_loading(name);
    if !descriptors.is_empty() {
        functions.extend(
            image
                .lea_references(&descriptors)
                .into_iter()
                .filter_map(|(_, site)| image.function(site).map(|(start, _)| start)),
        );
    }
    functions.sort_unstable();
    functions.dedup();
    functions
}

fn fn_size(image: &Image, function: usize) -> Option<usize> {
    image
        .function(function)
        .filter(|&(start, _)| start == function)
        .map(|(start, end)| end - start)
}

/// Whether `function` is as long as `TimelineSelector::tick` and tests the
/// force flag it is given in `r8b` (either directly or after copying
/// `r8d`/`r8b` into a callee-saved register like `ebx`).
fn is_tick(image: &Image, function: usize) -> bool {
    if fn_size(image, function).is_none_or(|sz| !(120..450).contains(&sz)) {
        return false;
    }
    let Some(body) = code::function(image, function) else { return false };
    let mut force_regs = vec![Register::R8];
    for ins in body.iter().take(24) {
        if ins.op_count() != 2 || ins.op0_kind() != OpKind::Register || ins.op1_kind() != OpKind::Register {
            continue;
        }
        if ins.mnemonic() == Mnemonic::Mov
            && matches!(ins.op1_register(), Register::R8L | Register::R8D | Register::R8)
        {
            force_regs.push(ins.op0_register().full_register());
        } else if ins.mnemonic() == Mnemonic::Test
            && ins.op0_register() == ins.op1_register()
            && ins.op0_register().size() == 1
            && force_regs.contains(&ins.op0_register().full_register())
        {
            return true;
        }
    }
    false
}

/// Checks whether `function` contains a memory operand with displacement `disp`.
fn uses_disp(body: &[Instruction], disp: u64) -> bool {
    body.iter().any(|ins| {
        (0..ins.op_count()).any(|i| {
            ins.op_kind(i) == OpKind::Memory
                && !ins.is_ip_rel_memory_operand()
                && ins.memory_displacement64() == disp
        })
    })
}

/// Checks whether `function` has `cmp byte [reg + disp], imm` for a signed displacement.
fn checks_byte_imm(body: &[Instruction], signed_disp: i64, imm: u64) -> bool {
    body.iter().any(|ins| {
        ins.mnemonic() == Mnemonic::Cmp
            && ins.op_count() == 2
            && ins.op0_kind() == OpKind::Memory
            && ins.memory_size().size() == 1
            && ins.memory_displacement64() as i64 == signed_disp
            && matches!(
                ins.op1_kind(),
                OpKind::Immediate8 | OpKind::Immediate8to32 | OpKind::Immediate8to64
            )
            && ins.immediate(1) == imm
    })
}

/// Whether `body`, given a pointer just past a relationship entry, tests
/// "ignored and not blocked": the flag at -6 set and the type at -5 not 2.
/// 2208 does it inline; 2498 calls a small predicate on the entry's start,
/// `cmp byte [rcx + type], 2; setne al; and al, [rcx + type - 1]`.
fn checks_ignored(image: &Image, body: &[Instruction]) -> bool {
    (checks_byte_imm(body, -6, 0) && checks_byte_imm(body, -5, u64::from(RELATIONSHIP_BLOCKED)))
        || ignored_predicate(image, body).is_some()
}

/// The small predicate `body` calls on a relationship entry to test "ignored
/// and not blocked", as from 0.1.0.2498 (see [`checks_ignored`]).
fn ignored_predicate(image: &Image, body: &[Instruction]) -> Option<usize> {
    body.windows(3).find_map(|window| {
        let [step, copy, call] = window else { return None };
        // `add reg, -size; mov rcx, reg; call predicate`
        if step.mnemonic() != Mnemonic::Add
            || step.op0_kind() != OpKind::Register
            || !matches!(step.op1_kind(), OpKind::Immediate8to64 | OpKind::Immediate32to64)
            || copy.mnemonic() != Mnemonic::Mov
            || copy.op0_register() != Register::RCX
            || copy.op1_kind() != OpKind::Register
            || copy.op1_register() != step.op0_register()
            || call.mnemonic() != Mnemonic::Call
            || call.op0_kind() != OpKind::NearBranch64
        {
            return None;
        }
        let size = (step.immediate(1) as i64).wrapping_neg();
        // A leaf without unwind data: decode up to its `ret`.
        let target = call.near_branch_target() as usize;
        let bytes = image.read(target, 0x20)?;
        let mut predicate: Vec<Instruction> = Vec::new();
        for ins in code::instructions(bytes, target) {
            predicate.push(ins);
            if ins.mnemonic() == Mnemonic::Ret {
                break;
            }
        }
        if predicate.last().is_none_or(|ins| ins.mnemonic() != Mnemonic::Ret) {
            return None;
        }
        let predicate = &predicate[..];
        let reads = |disp: i64| {
            predicate.iter().any(|ins| {
                (0..ins.op_count()).any(|op| {
                    ins.op_kind(op) == OpKind::Memory
                        && ins.memory_base() == Register::RCX
                        && ins.memory_size().size() == 1
                        && ins.memory_displacement64() as i64 == disp
                })
            })
        };
        (checks_byte_imm(predicate, size - 5, u64::from(RELATIONSHIP_BLOCKED))
            && predicate.iter().any(|ins| ins.mnemonic() == Mnemonic::Setne)
            && reads(size - 6))
        .then_some(target)
    })
}

/// How Phoenix asks whether a message comes from a blocked or ignored user:
/// `is_message_blocked` and `is_message_ignored`, which the timeline still
/// calls one after the other, and, from 2.0.102036, a check that does both
/// at once, which badges, notifications and sounds use instead of the two.
/// They call it until 2.0.102217. From 2.0.102220 it is inlined into them,
/// and what they call is the check of one user, for each of the message's.
struct MessageChecks {
    blocked: usize,
    ignored: usize,
    shape: Option<EitherShape>,
    /// The checks that do both, where the build has them.
    either: Vec<usize>,
}

impl MessageChecks {
    /// With every check that does both: found through the calls to the
    /// predicate, so cheap only while the image's calls are indexed.
    fn found(image: &Image, blocked: usize, ignored: usize) -> Self {
        let shape = EitherShape::of(image, blocked, ignored);
        let either = shape
            .as_ref()
            .map(|shape| {
                let asking = caller_functions(image, shape.predicate);
                let through_users = asking
                    .iter()
                    .filter(|&&function| shape.checks_user(image, function))
                    .flat_map(|&check| caller_functions(image, check));
                let mut either: Vec<usize> = asking
                    .iter()
                    .copied()
                    .chain(through_users)
                    .filter(|&function| shape.matches(image, function))
                    .collect();
                either.sort_unstable();
                either.dedup();
                either
            })
            .unwrap_or_default();
        Self { blocked, ignored, shape, either }
    }

    /// With the checks that do both among the functions `callers` call.
    fn called_by(image: &Image, blocked: usize, ignored: usize, callers: &[usize]) -> Self {
        let shape = EitherShape::of(image, blocked, ignored);
        let either = shape
            .as_ref()
            .map(|shape| {
                let mut either: Vec<usize> = callers
                    .iter()
                    .filter_map(|&caller| code::call_targets(image, caller))
                    .flatten()
                    .filter(|&function| shape.matches(image, function))
                    .collect();
                either.sort_unstable();
                either.dedup();
                either
            })
            .unwrap_or_default();
        Self { blocked, ignored, shape, either }
    }

    /// Whether `function` asks about a message's users: it calls both
    /// checks, or one that does both, or has that one inlined.
    fn made_by(&self, image: &Image, function: usize) -> bool {
        code::call_targets(image, function).is_some_and(|targets| {
            (targets.contains(&self.blocked) && targets.contains(&self.ignored))
                || targets.iter().any(|target| self.either.contains(target))
        }) || (!self.either.contains(&function)
            && self.shape.as_ref().is_some_and(|shape| shape.asks_each_user(image, function).is_some()))
    }
}

/// What a check that asks in one go whether a message's author, or a user
/// behind its interaction, is blocked or ignored looks like. It reads the
/// same `Message` fields as `is_message_blocked`.
///
/// Until 2.0.102217 it looks each user up itself: it reads the relationship
/// table `is_message_blocked` reads, tests the blocked type, and calls the
/// "ignored and not blocked" predicate `is_message_ignored` calls. In
/// 2.0.102220 it calls a check of one user that does so.
struct EitherShape {
    blocked: usize,
    ignored: usize,
    layout: MessageLayout,
    table: u64,
    predicate: usize,
}

impl EitherShape {
    /// The shape, where `is_message_ignored` calls a predicate (from
    /// 0.1.0.2498).
    fn of(image: &Image, blocked: usize, ignored: usize) -> Option<Self> {
        let layout = detect_message_layout(&code::function(image, blocked)?)?;
        let table = relationships_len_offset(image, blocked).ok()?;
        let predicate = ignored_predicate(image, &code::function(image, ignored)?)?;
        Some(Self { blocked, ignored, layout, table, predicate })
    }

    /// Whether `function` is a check that does both, and only that.
    fn matches(&self, image: &Image, function: usize) -> bool {
        function != self.blocked
            && function != self.ignored
            && (code::function(image, function).is_some_and(|body| {
                detect_message_layout(&body) == Some(self.layout) && self.looks_up(image, &body)
            }) || self.asks_each_user(image, function).is_some_and(|check| {
                code::call_targets(image, function)
                    .is_some_and(|targets| targets.iter().all(|&target| target == check))
            }))
    }

    /// Whether `body` looks a user up in the relationship table and tests
    /// the entry for blocked, and for ignored.
    fn looks_up(&self, image: &Image, body: &[Instruction]) -> bool {
        uses_disp(body, self.table)
            && checks_byte_imm(body, -5, u64::from(RELATIONSHIP_BLOCKED))
            && ignored_predicate(image, body) == Some(self.predicate)
    }

    /// Whether `function` is a check of one user, `fn(store, user) -> bool`:
    /// it looks up one, in the table of the store it is given first.
    fn checks_user(&self, image: &Image, function: usize) -> bool {
        code::function(image, function).is_some_and(|body| {
            let mut empty = body.iter().enumerate().filter(|(_, ins)| {
                ins.mnemonic() == Mnemonic::Cmp
                    && ins.op0_kind() == OpKind::Memory
                    && code::displacement(ins, ins.memory_base()) == Some(self.table as usize)
            });
            let (Some((at, first)), None) = (empty.next(), empty.next()) else { return false };
            code::argument_in(&body, at, first.memory_base()) == Some(Register::RCX)
                && self.looks_up(image, &body)
        })
    }

    /// The check of one user that `function` calls for the users of the
    /// message it is given second: for its author, and again for those
    /// behind its interaction.
    fn asks_each_user(&self, image: &Image, function: usize) -> Option<usize> {
        let body = code::function(image, function)?;
        // Most functions end here, before the longer look at their fields.
        if detect_message_layout(&body) != Some(self.layout) {
            return None;
        }
        let fields = code::argument_fields(&body, Register::RDX);
        if ![self.layout.msg_author, self.layout.msg_interaction, self.layout.msg_interaction_meta]
            .iter()
            .all(|field| fields.contains(field))
        {
            return None;
        }
        let calls: Vec<(usize, usize)> = body
            .iter()
            .enumerate()
            .filter(|(_, ins)| ins.mnemonic() == Mnemonic::Call && ins.op0_kind() == OpKind::NearBranch64)
            .map(|(at, ins)| (at, ins.near_branch64() as usize))
            .collect();
        let check = calls
            .iter()
            .find(|&&(at, check)| self.given_author(&body, at) && self.checks_user(image, check))?
            .1;
        (calls.iter().filter(|&&(_, target)| target == check).count() > 1).then_some(check)
    }

    /// Whether the call at `body[at]` is given, second, the ID of the author
    /// of the message the function itself is given second.
    fn given_author(&self, body: &[Instruction], at: usize) -> bool {
        // The field the register held at an instruction was loaded from.
        let loaded = |at: usize, register: Register, field: usize| {
            let from = code::last_write(body, at, register)?;
            let load = &body[from];
            let base = load.memory_base();
            (load.mnemonic() == Mnemonic::Mov
                && load.op0_register() == register
                && load.op1_kind() == OpKind::Memory
                && code::displacement(load, base) == Some(field))
            .then_some((from, base))
        };
        loaded(at, Register::RDX, self.layout.arc_user_id)
            .and_then(|(from, author)| loaded(from, author, self.layout.msg_author))
            .is_some_and(|(from, message)| code::argument_in(body, from, message) == Some(Register::RDX))
    }
}

/// `VecDeque::as_slices` in `build`: the first function it calls after the
/// spam check that is shaped as [`is_as_slices`]. Until 2.0.100863 it was
/// also called before the check; 2.0.101321 inlines that call.
fn as_slices_in(image: &Image, build: usize, spam: usize) -> Option<usize> {
    let targets = code::call_targets(image, build)?;
    let spam_pos = targets.iter().position(|&t| t == spam)?;
    targets[spam_pos + 1..].iter().copied().find(|&t| is_as_slices(image, t))
}

/// Whether the function at `function` is `VecDeque<(Arc<Message>, _)>::
/// as_slices(out, deque) -> out`: small, it scales three indices by the
/// 16-byte entry, stores four pointers to `out` and returns it.
fn is_as_slices(image: &Image, function: usize) -> bool {
    if fn_size(image, function).is_none_or(|size| size >= 300) {
        return false;
    }
    let Some(body) = code::function(image, function) else { return false };
    let scaled = body
        .iter()
        .filter(|ins| {
            ins.mnemonic() == Mnemonic::Shl
                && ins.op0_kind() == OpKind::Register
                && ins.op0_register().is_gpr64()
                && ins.op1_kind() == OpKind::Immediate8
                && ins.immediate8() == 4
        })
        .count();
    let stores = |offset: usize| {
        body.iter().enumerate().any(|(at, ins)| {
            ins.mnemonic() == Mnemonic::Mov
                && ins.op0_kind() == OpKind::Memory
                && ins.op1_kind() == OpKind::Register
                && code::displacement(ins, ins.memory_base()) == Some(offset)
                && code::argument_in(&body, at, ins.memory_base()) == Some(Register::RCX)
        })
    };
    let returns_out = body.iter().enumerate().any(|(at, ins)| {
        ins.mnemonic() == Mnemonic::Mov
            && ins.op0_register() == Register::RAX
            && ins.op1_kind() == OpKind::Register
            && code::argument_in(&body, at, ins.op1_register()) == Some(Register::RCX)
    });
    scaled >= 3 && [0, 8, 0x10, 0x18].into_iter().all(stores) && returns_out
}

/// Extracts `is_message_blocked` and `is_message_ignored` from `prepare_row`
/// and cross-checks them against `collapsed_reason_with_spam`.
///
/// Newer builds wrap `is_message_blocked` / `is_message_ignored` in a small
/// thread-starter helper for `prepare_row` and `collapsed_reason`, while
/// notifications, sound, and reply quotes still call the inner helpers.
fn find_msg_rel_helpers(
    image: &Image,
    prepare_row: usize,
    spam_redaction: usize,
) -> Result<(usize, usize), String> {
    let targets = code::call_targets(image, prepare_row).ok_or("prepare_row is unmapped")?;
    let spam_pos = targets
        .iter()
        .position(|&t| t == spam_redaction)
        .ok_or("prepare_row does not call spam_redaction")?;
    if spam_pos < 2 || spam_pos + 1 >= targets.len() {
        return Err("prepare_row spam_redaction call order changed".into());
    }
    let blocked = targets[spam_pos - 2];
    let ignored = targets[spam_pos - 1];
    let collapsed_with_spam = targets[spam_pos + 1];
    let cws_targets = code::call_targets(image, collapsed_with_spam)
        .ok_or("collapsed_reason_with_spam is unmapped")?;
    let collapsed = *cws_targets
        .first()
        .ok_or("collapsed_reason_with_spam has no callees")?;
    let col_targets = code::call_targets(image, collapsed).ok_or("collapsed_reason is unmapped")?;
    if col_targets.len() < 2 || col_targets[0] != blocked || col_targets[1] != ignored {
        return Err("is_message_blocked / is_message_ignored cross-check failed".into());
    }
    if fn_size(image, blocked).is_some_and(|sz| sz < 600)
        && fn_size(image, ignored).is_some_and(|sz| sz < 600)
        && let (Some(inner_b), Some(inner_i)) = (
            code::call_targets(image, blocked).and_then(|ts| ts.first().copied()),
            code::call_targets(image, ignored).and_then(|ts| ts.first().copied()),
        )
        && inner_b != inner_i
        && fn_size(image, inner_b).is_some_and(|sz| sz >= 600)
        && fn_size(image, inner_i).is_some_and(|sz| sz >= 600)
    {
        return Ok((inner_b, inner_i));
    }
    Ok((blocked, ignored))
}

/// Detects the `Message` / `User` / `Interaction` layout from `is_message_blocked`.
fn detect_message_layout(body: &[Instruction]) -> Option<MessageLayout> {
    KNOWN_LAYOUTS.into_iter().find(|layout| {
        uses_disp(body, layout.msg_author as u64)
            && uses_disp(body, layout.msg_interaction as u64)
            && uses_disp(body, layout.msg_interaction_meta as u64)
            && uses_disp(body, layout.arc_user_id as u64)
            && uses_disp(body, layout.interaction_user_id as u64)
    })
}

/// Extracts the `store.relationships` length offset from `is_message_blocked`
/// (`cmp qword [rsi + disp32], 0`).
fn relationships_len_offset(image: &Image, is_msg_blocked: usize) -> Result<u64, String> {
    let body = code::function(image, is_msg_blocked).ok_or("is_message_blocked is unmapped")?;
    body.iter()
        .find_map(|ins| {
            (ins.mnemonic() == Mnemonic::Cmp
                && ins.op_count() == 2
                && ins.op0_kind() == OpKind::Memory
                && ins.memory_size().size() == 8
                && matches!(ins.op1_kind(), OpKind::Immediate8to64 | OpKind::Immediate32to64)
                && ins.immediate(1) == 0
                && (0x1000..0x40000).contains(&ins.memory_displacement64()))
            .then_some(ins.memory_displacement64())
        })
        .ok_or_else(|| "relationships table offset was not found in is_message_blocked".into())
}

/// Extracts `User.bot`'s offset inside `User` from `User::serialize` / `User::fmt`.
fn user_bot_offset(image: &Image, user_serialize: usize) -> Result<usize, String> {
    let (start, end) = image
        .function(user_serialize)
        .filter(|&(s, _)| s == user_serialize)
        .ok_or("User::serialize is missing")?;
    if code::loads_text(image, user_serialize, USER_SERIALIZE_ANCHOR).is_none() {
        return Err("User::serialize anchor changed".into());
    }
    let field_load = code::loads_text(image, user_serialize, USER_BOT_ANCHOR)
        .filter(|site| (start..end).contains(site))
        .ok_or("User::serialize does not serialize bot")?;
    let body = code::function(image, user_serialize).ok_or("User::serialize is unmapped")?;
    let load_idx = body
        .iter()
        .position(|ins| ins.ip() as usize == field_load)
        .ok_or("User.bot load instruction was not found")?;
    let start_idx = load_idx.saturating_sub(6);
    let offset = body[start_idx..load_idx]
        .iter()
        .rev()
        .find_map(|ins| {
            (ins.mnemonic() == Mnemonic::Lea
                && ins.op_count() == 2
                && ins.op0_kind() == OpKind::Register
                && ins.op0_register() == Register::R9
                && ins.op1_kind() == OpKind::Memory
                && !matches!(
                    ins.memory_base(),
                    Register::None | Register::RIP | Register::RSP | Register::RBP
                ))
            .then_some(ins.memory_displacement64() as usize)
        })
        .ok_or("User.bot field address was not found")?;
    (0x40..0x200)
        .contains(&offset)
        .then_some(offset)
        .ok_or_else(|| format!("User.bot offset {offset:#x} is implausible"))
}

/// Extracts `get_message` and validates `Message` reference offsets
/// from `prepare_row` -> `resolve_thread_starter`.
fn resolve_get_message(
    image: &Image,
    prepare_row: usize,
    layout: MessageLayout,
) -> Result<usize, String> {
    let targets = code::call_targets(image, prepare_row).ok_or("prepare_row is unmapped")?;
    let resolve_starter = targets
        .into_iter()
        .take(4)
        .find(|&t| {
            fn_size(image, t).is_some_and(|sz| (180..700).contains(&sz))
                && code::function(image, t).is_some_and(|body| {
                    checks_byte_imm(&body, layout.msg_kind as i64, u64::from(MSG_TYPE_THREAD_STARTER))
                        && layout.msg_reference_type.is_none_or(|off| checks_byte_imm(&body, off as i64, 0))
                        && uses_disp(&body, layout.msg_reference as u64)
                        && uses_disp(
                            &body,
                            layout.msg_referenced_tag.unwrap_or(layout.msg_referenced_msg) as u64,
                        )
                })
        })
        .ok_or("resolve_thread_starter was not found in prepare_row")?;
    let starter_targets =
        code::call_targets(image, resolve_starter).ok_or("resolve_thread_starter is unmapped")?;
    let get_message = starter_targets
        .into_iter()
        .find(|&t| fn_size(image, t).is_some_and(|sz| (200..800).contains(&sz)))
        .ok_or("MessageStore::get_message was not found in resolve_thread_starter")?;
    Ok(get_message)
}

/// `[rbp + disp]` with no index register.
fn rbp_slot(ins: &Instruction, operand: u32) -> Option<i64> {
    (ins.op_kind(operand) == OpKind::Memory
        && ins.memory_base() == Register::RBP
        && ins.memory_index() == Register::None)
        .then(|| ins.memory_displacement64() as i64)
}

/// Checks that the `call` at `site` is the message row asking `quote` for a
/// reply header, in a shape whose "no header" value this hook writes. Until
/// 2.0.101321 the row builds the header in its frame and copies it to a slot:
///
/// ```text
///   cmp byte [rbp+kind], 0x13 ; jne none     (only replies get a header)
///   lea rcx, [rbp+out] ... call quote
///   lea rdi, [rbp+slot] ; lea rsi, [rbp+out] ; mov ecx, 0xe8 ; rep movsb
/// none:
///   or qword [rbp+slot], -1                  (the row's "no header")
/// ```
///
/// From 2.0.101652 the row asks a helper for the header, which has the
/// builder write straight into its own result:
///
/// ```text
///   mov rbx, rcx                             (the helper's result)
///   cmp byte [message+kind], 0x13 ; jne none
///   mov rcx, rbx ... call quote ; jmp done
/// none:
///   mov qword [rbx], -1                      (the row's "no header")
/// done:
///   mov rax, rbx ... ret
/// ```
///
/// Either way a first qword of -1 in `out` is what the row itself stores
/// when a message has no reply header, and nothing else in `out` is read
/// then.
fn reply_call_at(image: &Image, site: usize, quote: usize) -> Option<()> {
    let (start, _) = image.function(site)?;
    let body = code::function(image, start)?;
    let at = body.iter().position(|ins| ins.ip() as usize == site)?;
    let call = &body[at];
    if call.mnemonic() != Mnemonic::Call || call.near_branch_target() as usize != quote {
        return None;
    }
    // The reply-only branch and where it goes for other messages.
    let window = &body[at.saturating_sub(24)..at];
    let none = window.windows(2).find_map(|pair| {
        let [cmp, jne] = pair else { return None };
        (cmp.mnemonic() == Mnemonic::Cmp
            && cmp.op0_kind() == OpKind::Memory
            && cmp.memory_size().size() == 1
            && cmp.memory_index() == Register::None
            && matches!(
                cmp.op1_kind(),
                OpKind::Immediate8 | OpKind::Immediate8to32 | OpKind::Immediate8to64
            )
            && cmp.immediate(1) == u64::from(MSG_TYPE_REPLY)
            && jne.mnemonic() == Mnemonic::Jne)
            .then(|| (cmp.memory_base(), jne.near_branch_target() as usize))
    })?;
    let none_at = body.iter().position(|ins| ins.ip() as usize == none.1)?;
    if none.0 == Register::RBP && reply_copied_at(&body, at, none_at) {
        return Some(());
    }
    reply_returned_at(&body, at, none_at, none.0).then_some(())
}

/// The shape until 2.0.101321 (see [`reply_call_at`]): the header built in
/// the row's frame and copied to its slot, which the other branch marks
/// empty.
fn reply_copied_at(body: &[Instruction], at: usize, none_at: usize) -> bool {
    let out = body[at.saturating_sub(16)..at].iter().rev().find_map(|ins| {
        (ins.mnemonic() == Mnemonic::Lea
            && ins.op0_kind() == OpKind::Register
            && ins.op0_register() == Register::RCX)
            .then(|| rbp_slot(ins, 1))
            .flatten()
    });
    let Some(out) = out else { return false };
    // The copy of the header into the row's slot.
    let Some(after) = body.get(at + 1..at + 8) else { return false };
    let slot = after.iter().find_map(|ins| {
        (ins.mnemonic() == Mnemonic::Lea && ins.op0_register() == Register::RDI)
            .then(|| rbp_slot(ins, 1))
            .flatten()
    });
    let Some(slot) = slot else { return false };
    let source = after.iter().any(|ins| {
        ins.mnemonic() == Mnemonic::Lea
            && ins.op0_register() == Register::RSI
            && rbp_slot(ins, 1) == Some(out)
    });
    let size = after.iter().any(|ins| {
        ins.mnemonic() == Mnemonic::Mov
            && ins.op0_register() == Register::ECX
            && ins.op1_kind() == OpKind::Immediate32
            && (8..=MOST_REPLY_HEADER).contains(&ins.immediate(1))
    });
    let copy = after
        .iter()
        .any(|ins| ins.mnemonic() == Mnemonic::Movsb && ins.has_rep_prefix());
    // The branch for messages without a header marks the same slot empty.
    let marks = &body[none_at];
    let marks_none = marks.mnemonic() == Mnemonic::Or
        && marks.memory_size().size() == 8
        && rbp_slot(marks, 0) == Some(slot)
        && marks.immediate(1) == u64::MAX;
    source && size && copy && marks_none
}

/// The shape from 2.0.101652 (see [`reply_call_at`]): the header built
/// straight into the helper's result, which the other branch marks empty
/// before both return it. `message` holds the message whose type was
/// checked, which the builder is given second.
fn reply_returned_at(body: &[Instruction], at: usize, none_at: usize, message: Register) -> bool {
    // `mov reg, source` as the last write of `reg` before the call.
    let copied_into = |register: Register| {
        code::last_write(body, at, register)
            .filter(|&index| index + 16 >= at)
            .filter(|&index| {
                let ins = &body[index];
                ins.mnemonic() == Mnemonic::Mov
                    && ins.op0_register() == register
                    && ins.op1_kind() == OpKind::Register
            })
            .map(|index| (index, body[index].op1_register()))
    };
    let passes_message = copied_into(Register::RDX).is_some_and(|(_, source)| source == message);
    // `out` is a register holding the helper's own first argument.
    let out = copied_into(Register::RCX)
        .filter(|&(index, source)| code::argument_in(body, index, source) == Some(Register::RCX))
        .map(|(_, source)| source);
    let Some(out) = out else { return false };
    // The other branch stores -1 to the result's first qword...
    let marks = &body[none_at];
    let marks_none = marks.mnemonic() == Mnemonic::Mov
        && marks.op0_kind() == OpKind::Memory
        && marks.memory_size().size() == 8
        && marks.memory_base() == out
        && marks.memory_index() == Register::None
        && marks.memory_displacement64() == 0
        && marks.op1_kind() == OpKind::Immediate32to64
        && marks.immediate(1) == u64::MAX;
    // ...and falls through to where the call jumps: the result returned.
    let done = marks.next_ip();
    let joins = body.get(at + 1).is_some_and(|jmp| {
        jmp.mnemonic() == Mnemonic::Jmp && jmp.near_branch_target() == done
    });
    let returns = body.get(none_at + 1).is_some_and(|ins| {
        ins.ip() == done
            && ins.mnemonic() == Mnemonic::Mov
            && ins.op0_register() == Register::RAX
            && ins.op1_kind() == OpKind::Register
            && ins.op1_register() == out
    });
    passes_message && marks_none && joins && returns
}

/// Which of the reply header builder's arguments, counted from 1, is the
/// store that `is_message_blocked` and `is_message_ignored` take: the
/// builder loads it from its frame and passes it on, first, to the helper
/// that calls those two. It was the sixth until 2.0.100863, and is the
/// seventh in 2.0.101321.
fn quote_store_argument(
    image: &Image,
    quote: usize,
    is_msg_blocked: usize,
    is_msg_ignored: usize,
) -> Result<usize, String> {
    let body = code::function(image, quote).ok_or("reply header builder is unmapped")?;
    // The frame: pushes, `sub rsp, size` (or `mov eax, size; call probe;
    // sub rsp, rax` for a frame over a page), `lea rbp, [rsp + bias]`.
    let (mut pushes, mut size, mut bias, mut probed) = (0i64, None, None, None);
    for ins in body.iter().take(16) {
        match ins.mnemonic() {
            Mnemonic::Push => pushes += 1,
            Mnemonic::Mov if ins.op0_register() == Register::EAX && ins.op1_kind() == OpKind::Immediate32 => {
                probed = Some(i64::from(ins.immediate32()));
            }
            Mnemonic::Sub if ins.op0_register() == Register::RSP => match ins.op1_kind() {
                OpKind::Immediate32to64 | OpKind::Immediate8to64 => size = Some(ins.immediate(1) as i64),
                OpKind::Register if ins.op1_register() == Register::RAX => size = probed,
                _ => {}
            },
            Mnemonic::Lea
                if ins.op0_register() == Register::RBP && ins.memory_base() == Register::RSP =>
            {
                bias = Some(ins.memory_displacement64() as i64);
                break;
            }
            _ => {}
        }
    }
    let (size, bias) = size.zip(bias).ok_or("reply header builder frame changed")?;
    // Argument `n` (from the fifth) is `8 * n` above the return address.
    let slot = |n: usize| 8 * n as i64 + 8 * pushes + size - bias;
    let passed_to_helper = |n: usize| {
        let holders: Vec<Register> = body
            .iter()
            .filter(|ins| {
                ins.mnemonic() == Mnemonic::Mov
                    && ins.op0_kind() == OpKind::Register
                    && rbp_slot(ins, 1) == Some(slot(n))
            })
            .map(Instruction::op0_register)
            .collect();
        !holders.is_empty()
            && body.iter().enumerate().any(|(i, ins)| {
                ins.mnemonic() == Mnemonic::Call
                    && body[i.saturating_sub(4)..i].iter().any(|arg| {
                        arg.mnemonic() == Mnemonic::Mov
                            && arg.op0_register() == Register::RCX
                            && arg.op1_kind() == OpKind::Register
                            && holders.contains(&arg.op1_register())
                    })
                    && code::call_targets(image, ins.near_branch_target() as usize)
                        .is_some_and(|targets| targets.starts_with(&[is_msg_blocked, is_msg_ignored]))
            })
    };
    match (5..=MOST_ARGUMENTS).filter(|&n| passed_to_helper(n)).collect::<Vec<_>>()[..] {
        [n] => Ok(n),
        [] => Err("reply header builder no longer takes the store".into()),
        _ => Err("reply header builder passes several arguments as the store".into()),
    }
}

/// The most arguments a reply header builder is looked at for.
const MOST_ARGUMENTS: usize = 16;

pub(crate) fn find(anchors: &settings::Anchors) -> Sites {
    let image = anchors.image;
    let not_loaded: HashSet<usize> = anchors
        .functions_loading(NOT_LOADED_ANCHOR)
        .into_iter()
        .chain(anchors.functions_loading(NOT_LOADED_KIND_ANCHOR))
        .collect();

    // The check's callers are `prepare_timeline_row` (the one loading the
    // placeholder), `build_timeline_items` and, from 2498, the channel
    // prefetcher.
    let spam_pair = unique(
        experiment_checks(anchors, SPAM_REDACTION_ANCHOR)
            .into_iter()
            .filter(|&f| {
                let callers = caller_functions(image, f);
                callers.len() >= 2 && callers.iter().filter(|c| not_loaded.contains(c)).count() == 1
            }),
        "spam redaction check",
    );

    let (build_timeline, prepare_row, as_slices) = match &spam_pair {
        Ok(spam_fn) => {
            let spam_fn = *spam_fn;
            let callers = caller_functions(image, spam_fn);
            let prep = callers
                .iter()
                .copied()
                .find(|c| not_loaded.contains(c))
                .ok_or_else(|| "prepare_timeline_row was not found".to_owned());
            // `build_timeline_items` walks the message deque as slices
            // before and after the check, and has a single caller.
            let builds: Vec<(usize, usize)> = callers
                .iter()
                .copied()
                .filter(|c| !not_loaded.contains(c) && caller_functions(image, *c).len() == 1)
                .filter_map(|c| as_slices_in(image, c, spam_fn).map(|slices| (c, slices)))
                .collect();
            match builds[..] {
                [(build, slices)] => (Ok(build), prep, Ok(slices)),
                [] => {
                    let error = "build_timeline_items was not found".to_owned();
                    (Err(error.clone()), prep, Err(error))
                }
                _ => {
                    let error = "build_timeline_items had several candidates".to_owned();
                    (Err(error.clone()), prep, Err(error))
                }
            }
        }
        Err(error) => (Err(error.clone()), Err(error.clone()), Err(error.clone())),
    };

    let timeline_tick = build_timeline.clone().and_then(|build_fn| {
        let diff_fn = unique(caller_functions(image, build_fn), "TimelineSelector::diff")?;
        let mut ticks = Vec::new();
        let mut ticks_of = |poll: usize| {
            if fn_size(image, poll).is_some_and(|sz| (150..1000).contains(&sz)) {
                ticks.extend(caller_functions(image, poll).into_iter().filter(|&tick| is_tick(image, tick)));
            }
        };
        // `tick` -> `poll` -> a small wrapper -> `diff`; from 2.0.101652
        // the wrapper is inlined into `poll`. How long `poll` is does not
        // tell the two apart (it is 501 bytes with it in 2.0.102170 and 484
        // in 2.0.102306); that a tick tests its force flag does.
        for wrapper in caller_functions(image, diff_fn) {
            for poll in caller_functions(image, wrapper) {
                ticks_of(poll);
            }
            ticks_of(wrapper);
        }
        unique(ticks, "TimelineSelector::tick")
    });

    let msg_rel = match (&prepare_row, &spam_pair) {
        (Ok(prep), Ok(spam_fn)) => find_msg_rel_helpers(image, *prep, *spam_fn),
        (Err(e), _) | (_, Err(e)) => Err(e.clone()),
    };

    let (rel_type, is_ignored) = match &msg_rel {
        Ok((is_msg_blocked, _)) => match relationships_len_offset(image, *is_msg_blocked) {
            Ok(rel_len_off) => {
                let mut pairs = Vec::new();
                let menus = anchors
                    .functions_loading(USER_POPOUT_ANCHOR)
                    .into_iter()
                    .chain(anchors.functions_loading(USER_OVERFLOW_ANCHOR));
                for popout in menus {
                    let Some(targets) = code::call_targets(image, popout) else {
                        continue;
                    };
                    for pair in targets.windows(2) {
                        let [a, b] = [pair[0], pair[1]];
                        if a == b {
                            continue;
                        }
                        if fn_size(image, a).is_none_or(|sz| !(180..450).contains(&sz))
                            || fn_size(image, b).is_none_or(|sz| !(180..450).contains(&sz))
                        {
                            continue;
                        }
                        let (Some(ba), Some(bb)) = (code::function(image, a), code::function(image, b))
                        else {
                            continue;
                        };
                        if uses_disp(&ba, rel_len_off)
                            && uses_disp(&bb, rel_len_off)
                            && checks_ignored(image, &bb)
                        {
                            pairs.push((a, b));
                        }
                    }
                }
                pairs.sort_unstable();
                pairs.dedup();
                match pairs.as_slice() {
                    [(a, b)] => (Ok(*a), Ok(*b)),
                    [] => (
                        Err("relationship_type helper was not found".into()),
                        Err("is_user_ignored helper was not found".into()),
                    ),
                    _ => (
                        Err("relationship_type helper had several candidates".into()),
                        Err("is_user_ignored helper had several candidates".into()),
                    ),
                }
            }
            Err(e) => (Err(e.clone()), Err(e)),
        },
        Err(e) => (Err(e.clone()), Err(e.clone())),
    };

    let rel_add: HashSet<usize> = anchors
        .functions_loading(RELATIONSHIP_ADD_ANCHOR)
        .into_iter()
        .collect();

    let checks: Result<MessageChecks, String> = msg_rel
        .as_ref()
        .map(|&(is_msg_blocked, is_msg_ignored)| MessageChecks::found(image, is_msg_blocked, is_msg_ignored))
        .map_err(Clone::clone);
    let layout = checks
        .as_ref()
        .ok()
        .and_then(|checks| code::function(image, checks.blocked))
        .and_then(|body| detect_message_layout(&body));

    let (update_read_state, update_last_msg, update_dm_unread, should_notify) =
        match &checks {
            Ok(checks) => {
                // Whether a function asks if the message's users are blocked or
                // ignored.
                let checks_users = |f: usize| checks.made_by(image, f);
                // Whether a function reads the ID and the channel of the
                // message it is given second.
                let reads_message = |f: usize| {
                    layout.zip(code::function(image, f)).is_some_and(|(layout, body)| {
                        let fields = code::argument_fields(&body, Register::RDX);
                        fields.contains(&layout.msg_id) && fields.contains(&layout.msg_channel)
                    })
                };
                // Push-replay / batch dispatch can also load `receiveMessage`
                // without loading `RELATIONSHIP_ADD`, but only the real
                // `receiveMessage` handler calls both `is_mention` and
                // `mention_kind` (at least two distinct `checks_users` helpers).
                let receive_msg = unique(
                    anchors
                        .functions_loading(RECEIVE_MESSAGE_ANCHOR)
                        .into_iter()
                        .filter(|&f| {
                            !rel_add.contains(&f)
                                && fn_size(image, f).is_some_and(|sz| sz > 10_000)
                                && code::call_targets(image, f).is_some_and(|ts| {
                                    let distinct: HashSet<usize> =
                                        ts.into_iter().filter(|&t| checks_users(t)).collect();
                                    distinct.len() >= 2
                                })
                        }),
                    "receiveMessage handler",
                );
                match receive_msg {
                    Ok(rm_fn) => {
                        let targets = code::call_targets(image, rm_fn).unwrap_or_default();
                        // Locate is_mention -> update_last_msg -> update_dm_unread.
                        // `update_last_msg` is known by what it reads of the
                        // message, and `update_dm_unread` by coming next and
                        // being called once more: how big each is changes with
                        // what the compiler inlines into it.
                        let mut last_cands = Vec::new();
                        let mut dm_cands = Vec::new();
                        let mut read_cands = Vec::new();
                        let mut mention_fns = HashSet::new();
                        for i in 0..targets.len() {
                            let t = targets[i];
                            if !checks_users(t) {
                                continue;
                            }
                            // Does `t` call another `checks_users` helper? If so, `t` is `mention_kind`,
                            // and the very next call is `update_read_state`.
                            let t_callees = code::call_targets(image, t).unwrap_or_default();
                            if t_callees.iter().any(|&sub| sub != t && checks_users(sub)) {
                                if let Some(&next) = targets.get(i + 1) {
                                    read_cands.push(next);
                                }
                                mention_fns.insert(t);
                            } else if let (Some(&n1), Some(&n2)) =
                                (targets.get(i + 1), targets.get(i + 2))
                                && targets.iter().filter(|&&x| x == n2).count() == 2
                                && reads_message(n1)
                                && fn_size(image, n2).is_some_and(|sz| sz >= 400)
                            {
                                last_cands.push(n1);
                                dm_cands.push(n2);
                                mention_fns.insert(t);
                            }
                        }
                        // In 2.0.102223 a function the handler calls does both:
                        // `mention_kind` is then a caller of `is_mention` that
                        // one of the handler's callees calls.
                        if read_cands.is_empty() {
                            let kinds: HashSet<usize> = mention_fns
                                .iter()
                                .flat_map(|&is_mention| caller_functions(image, is_mention))
                                .filter(|&f| f != rm_fn && checks_users(f))
                                .collect();
                            let counts: HashSet<usize> = kinds
                                .iter()
                                .flat_map(|&kind| caller_functions(image, kind))
                                .filter(|f| targets.contains(f))
                                .collect();
                            for count in counts {
                                let calls = code::call_targets(image, count).unwrap_or_default();
                                read_cands.extend(
                                    calls.windows(2).filter(|pair| kinds.contains(&pair[0])).map(|pair| pair[1]),
                                );
                            }
                            mention_fns.extend(kinds);
                        }
                        // 2208 and 2.0 call `should_desktop_notify` directly; 2498 calls
                        // it from a helper that passes the message on.
                        let is_notify = |t: usize| {
                            checks_users(t)
                                && !mention_fns.contains(&t)
                                && !code::call_targets(image, t)
                                    .unwrap_or_default()
                                    .iter()
                                    .any(|&sub| sub != t && checks_users(sub))
                        };
                        let mut notify_cands: Vec<usize> =
                            targets.iter().copied().filter(|&t| is_notify(t)).collect();
                        if notify_cands.is_empty() {
                            notify_cands = targets
                                .iter()
                                .copied()
                                .filter(|&t| !checks_users(t))
                                .filter_map(|t| code::call_targets(image, t))
                                .flatten()
                                .filter(|&t| is_notify(t))
                                .collect();
                        }
                        (
                            unique(read_cands, "update_read_state"),
                            unique(last_cands, "update_last_msg"),
                            unique(dm_cands, "update_dm_unread"),
                            unique(notify_cands, "should_desktop_notify"),
                        )
                    }
                    Err(e) => (Err(e.clone()), Err(e.clone()), Err(e.clone()), Err(e)),
                }
            }
            Err(e) => (
                Err(e.clone()),
                Err(e.clone()),
                Err(e.clone()),
                Err(e.clone()),
            ),
        };

    let should_sound = match &checks {
        Ok(checks) => {
            let msg_kind = layout.map(|layout| layout.msg_kind);
            // The sound settings page loads the name too, but calls no
            // message check. How big the function is changes with what the
            // compiler inlines into it.
            unique(
                anchors
                    .functions_loading(SOUND_MESSAGE_ANCHOR)
                    .into_iter()
                    .filter_map(|dispatcher| code::call_targets(image, dispatcher))
                    .flatten()
                    .filter(|&t| {
                        checks.made_by(image, t)
                            && code::function(image, t).is_some_and(|body| match msg_kind {
                                Some(off) => checks_byte_imm(
                                    &body,
                                    off as i64,
                                    u64::from(MSG_TYPE_THREAD_STARTER),
                                ),
                                None => KNOWN_LAYOUTS.iter().any(|l| {
                                    checks_byte_imm(
                                        &body,
                                        l.msg_kind as i64,
                                        u64::from(MSG_TYPE_THREAD_STARTER),
                                    )
                                }),
                            })
                    }),
                "should_play_sound",
            )
        }
        Err(e) => Err(e.clone()),
    };

    let user_serialize = {
        let mut matches: Vec<(usize, usize)> = anchors
            .functions_loading(USER_SERIALIZE_ANCHOR)
            .into_iter()
            .filter_map(|f| user_bot_offset(image, f).ok().map(|off| (f, off)))
            .collect();
        matches.sort_unstable();
        matches.dedup();
        match matches.as_slice() {
            [] => Err("User::serialize was not found".into()),
            [(first, expected), rest @ ..] => {
                if rest.iter().all(|&(_, off)| off == *expected) {
                    Ok(*first)
                } else {
                    Err("User::serialize candidates disagreed on User.bot offset".into())
                }
            }
        }
    };

    let not_loaded_quotes: HashSet<usize> = anchors
        .functions_loading(REPLY_NOT_LOADED_ANCHOR)
        .into_iter()
        .collect();
    let mut quotes: Vec<usize> = anchors
        .functions_loading(REPLY_BLOCKED_ANCHOR)
        .into_iter()
        .filter(|f| not_loaded_quotes.contains(f))
        .collect();
    // 2.0.102223 has a second copy, for the example messages of the
    // Accessibility settings. A chat's rows use the one its content builder
    // or a helper of it calls.
    if quotes.len() > 1
        && let Ok(content) = crate::projection::find_content(anchors)
        && let Some(helpers) = code::call_targets(image, content)
    {
        quotes.retain(|&quote| {
            caller_functions(image, quote)
                .iter()
                .any(|&caller| caller == content || helpers.contains(&caller))
        });
    }
    let reply_quote = unique(quotes, "reply header builder");
    let reply_call = reply_quote.clone().and_then(|quote| {
        unique(
            image
                .call_references(&[quote])
                .into_iter()
                .map(|(_, site)| site)
                .filter(|&site| reply_call_at(image, site, quote).is_some()),
            "message row's reply header call",
        )
    });

    Sites {
        reply_quote,
        reply_call,
        spam_redaction: spam_pair,
        build_timeline,
        as_slices,
        timeline_tick,
        prepare_row,
        rel_type,
        is_ignored,
        update_read_state,
        update_last_msg,
        update_dm_unread,
        should_notify,
        should_sound,
        user_serialize,
    }
}

pub(crate) struct Plan {
    spam_redaction: usize,
    build_timeline: usize,
    as_slices: usize,
    timeline_tick: usize,
    relationship_type: usize,
    is_user_ignored: usize,
    get_message: usize,
    update_read_state: usize,
    update_last_msg: usize,
    update_dm_unread: Option<usize>,
    should_notify: usize,
    should_sound: usize,
    arc_user_bot_offset: usize,
    layout: MessageLayout,
    /// The reply header builder, the return address of the one call that
    /// draws a chat message's header and which of the builder's arguments
    /// is the store, or why they cannot be hooked. Message filtering works
    /// without them.
    reply: Result<(usize, usize, usize), String>,
    /// The step that decides whether a message starts a new group, or why
    /// it cannot be hooked. Message filtering works without it.
    group: Result<usize, String>,
}

impl Plan {
    pub(crate) fn reply_check(&self) -> Result<(), &str> {
        self.reply.as_ref().map(|_| ()).map_err(String::as_str)
    }

    pub(crate) fn group_check(&self) -> Result<(), &str> {
        self.group.as_ref().map(|_| ()).map_err(String::as_str)
    }
}

/// The step `build_timeline_items` takes for each message to decide whether
/// it starts a new group: `fn(&mut state, &Message, day, status: u8, u8, u8)
/// -> bool`. The timeline calls it with the message (`lea rdx, [arc + 0x10]`,
/// since 2.0.102306 copied from a register that holds it) and its blocked or
/// ignored status (`movzx r9d, byte`); up to 0.1.0.2498 through a wrapper
/// that only adds the sixth argument. The step tests the status against 1
/// and 2, and the message's type against 0.
fn group_step(image: &Image, build_timeline: usize, layout: MessageLayout) -> Result<usize, String> {
    let is_step = |function: usize| {
        code::function(image, function).is_some_and(|body| {
            let compares_status = |value: u64| {
                body.iter().take(24).any(|ins| {
                    ins.mnemonic() == Mnemonic::Cmp
                        && ins.op0_kind() == OpKind::Register
                        && ins.op0_register() == Register::R9L
                        && ins.op1_kind() == OpKind::Immediate8
                        && ins.immediate(1) == value
                })
            };
            body.len() < 120
                && compares_status(1)
                && compares_status(2)
                && checks_byte_imm(&body, layout.msg_kind as i64, 0)
        })
    };
    let body = code::function(image, build_timeline).ok_or("build_timeline_items is unmapped")?;
    let steps = body.iter().enumerate().filter_map(|(index, ins)| {
        if ins.mnemonic() != Mnemonic::Call || ins.op0_kind() != OpKind::NearBranch64 {
            return None;
        }
        let before = &body[index.saturating_sub(6)..index];
        let status = before.iter().any(|arg| {
            arg.mnemonic() == Mnemonic::Movzx
                && arg.op0_register() == Register::R9D
                && arg.op1_kind() == OpKind::Memory
                && arg.memory_size().size() == 1
        });
        if !status || !given_arc_payload(&body, index) {
            return None;
        }
        let target = ins.near_branch64() as usize;
        if is_step(target) {
            return Some(target);
        }
        match code::call_targets(image, target).as_deref() {
            Some(&[inner]) if fn_size(image, target).is_some_and(|size| size < 0x40) && is_step(inner) => Some(inner),
            _ => None,
        }
    });
    unique(steps, "message grouping step")
}

/// Whether the call at `body[index]` is given, second, the address past the
/// counts of an arc: `lea rdx, [arc + 0x10]`, or a copy of a register that
/// was given it so.
fn given_arc_payload(body: &[Instruction], index: usize) -> bool {
    let payload = |at: usize| {
        let lea = &body[at];
        lea.mnemonic() == Mnemonic::Lea
            && lea.memory_index() == Register::None
            && !matches!(lea.memory_base(), Register::RBP | Register::RSP)
            && lea.memory_displacement64() == ARC_INNER_HEADER as u64
    };
    code::last_write(body, index, Register::RDX).is_some_and(|given| {
        payload(given)
            || (body[given].mnemonic() == Mnemonic::Mov
                && body[given].op1_kind() == OpKind::Register
                && code::last_write(body, given, body[given].op1_register()).is_some_and(payload))
    })
}

fn plan_reply(
    image: &Image,
    quote: &Site,
    call: &Site,
    is_msg_blocked: usize,
    is_msg_ignored: usize,
) -> Result<(usize, usize, usize), String> {
    let (quote, call) = (quote.clone()?, call.clone()?);
    if code::loads_text(image, quote, REPLY_BLOCKED_ANCHOR).is_none()
        || code::loads_text(image, quote, REPLY_NOT_LOADED_ANCHOR).is_none()
    {
        return Err("reply header builder changed".into());
    }
    reply_call_at(image, call, quote).ok_or("message row's reply header call changed")?;
    let store = quote_store_argument(image, quote, is_msg_blocked, is_msg_ignored)?;
    // `call rel32` is five bytes.
    Ok((quote, call + 5, store))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan(
    image: &Image,
    spam_redaction: &Site,
    build_timeline: &Site,
    as_slices: &Site,
    timeline_tick: &Site,
    prepare_row: &Site,
    rel_type: &Site,
    is_ignored: &Site,
    update_read_state: &Site,
    update_last_msg: &Site,
    update_dm_unread: &Site,
    should_notify: &Site,
    should_sound: &Site,
    user_serialize: &Site,
    reply_quote: &Site,
    reply_call: &Site,
) -> Result<Plan, String> {
    let spam_redaction = spam_redaction.clone()?;
    let build_timeline = build_timeline.clone()?;
    let as_slices = as_slices.clone()?;
    let timeline_tick = timeline_tick.clone()?;
    let prepare_row = prepare_row.clone()?;
    let relationship_type = rel_type.clone()?;
    let is_user_ignored = is_ignored.clone()?;
    let update_read_state = update_read_state.clone()?;
    let update_last_msg = update_last_msg.clone()?;
    let update_dm_unread = update_dm_unread.clone()?;
    let should_notify = should_notify.clone()?;
    let should_sound = should_sound.clone()?;
    let user_serialize = user_serialize.clone()?;

    // 1. Validate spam_redaction and its callers.
    if fn_size(image, spam_redaction).is_none()
        || loads_experiment(image, spam_redaction, SPAM_REDACTION_ANCHOR).is_none()
    {
        return Err("spam_redaction changed".into());
    }
    let bt_targets =
        code::call_targets(image, build_timeline).ok_or("build_timeline_items is unmapped")?;
    let spam_pos = bt_targets
        .iter()
        .position(|&t| t == spam_redaction)
        .ok_or("build_timeline_items no longer calls spam_redaction")?;
    if !bt_targets[spam_pos + 1..].contains(&as_slices) {
        return Err("build_timeline_items no longer calls as_slices after spam_redaction".into());
    }
    if !is_as_slices(image, as_slices) {
        return Err("VecDeque::as_slices changed".into());
    }

    // 2. Validate timeline_tick is given its force flag as the detour gives it.
    if !is_tick(image, timeline_tick) {
        return Err("TimelineSelector::tick ABI changed".into());
    }

    // 3. Validate prepare_row, is_message_blocked / is_message_ignored, Message offsets, and get_message.
    if code::loads_text(image, prepare_row, NOT_LOADED_ANCHOR)
        .or_else(|| code::loads_text(image, prepare_row, NOT_LOADED_KIND_ANCHOR))
        .is_none()
    {
        return Err("prepare_timeline_row changed".into());
    }
    let (is_msg_blocked, is_msg_ignored) =
        find_msg_rel_helpers(image, prepare_row, spam_redaction)?;
    let blocked_body =
        code::function(image, is_msg_blocked).ok_or("is_message_blocked is unmapped")?;
    let layout = detect_message_layout(&blocked_body)
        .ok_or("Message author/interaction offsets changed")?;
    let rel_len_off = relationships_len_offset(image, is_msg_blocked)?;
    let get_message = resolve_get_message(image, prepare_row, layout)?;

    // 4. Validate relationship_type and is_user_ignored.
    let rt_body = code::function(image, relationship_type).ok_or("relationship_type missing")?;
    let ig_body = code::function(image, is_user_ignored).ok_or("is_user_ignored missing")?;
    if !uses_disp(&rt_body, rel_len_off)
        || !uses_disp(&ig_body, rel_len_off)
        || !checks_ignored(image, &ig_body)
    {
        return Err("relationship helpers changed".into());
    }

    // 5. Validate notification & read-state hooks.
    for (addr, name) in [
        (update_read_state, "update_read_state"),
        (update_last_msg, "update_last_msg"),
        (update_dm_unread, "update_dm_unread"),
        (should_notify, "should_desktop_notify"),
        (should_sound, "should_play_sound"),
    ] {
        if fn_size(image, addr).is_none() {
            return Err(format!("{name} is missing"));
        }
    }
    if !code::function(image, update_last_msg).is_some_and(|body| {
        uses_disp(&body, layout.msg_id as u64) && uses_disp(&body, layout.msg_channel as u64)
    }) {
        return Err("Message id/channel offsets changed".into());
    }
    // The DM unread count is kept from blocked messages only where its
    // update still reads the message it is given.
    let update_dm_unread = code::function(image, update_dm_unread)
        .is_some_and(|body| code::argument_fields(&body, Register::RDX).contains(&layout.msg_channel))
        .then_some(update_dm_unread);
    // Plans run after the call index is gone: look only at what these call.
    let checks =
        MessageChecks::called_by(image, is_msg_blocked, is_msg_ignored, &[should_notify, should_sound]);
    if !checks.made_by(image, should_notify) {
        return Err("should_desktop_notify changed".into());
    }
    if !checks.made_by(image, should_sound) {
        return Err("should_play_sound changed".into());
    }

    // 6. Derive and validate User.bot offset.
    let bot_offset = user_bot_offset(image, user_serialize)?;
    let arc_user_bot_offset = ARC_INNER_HEADER + bot_offset;

    Ok(Plan {
        spam_redaction,
        build_timeline,
        as_slices,
        timeline_tick,
        relationship_type,
        is_user_ignored,
        get_message,
        update_read_state,
        update_last_msg,
        update_dm_unread,
        should_notify,
        should_sound,
        arc_user_bot_offset,
        layout,
        reply: plan_reply(image, reply_quote, reply_call, is_msg_blocked, is_msg_ignored),
        group: group_step(image, build_timeline, layout),
    })
}

/// # Safety
/// Must be called before Phoenix's entry point while no thread runs these functions.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: `plan` validated every function entry, ABI, and field offset.
    let hooks = unsafe {
        let build_timeline = protoncord_hook::hook(
            image,
            plan.build_timeline,
            protoncord_hook::detour!(build_timeline_detour, 7),
        )?;
        let spam_redaction = protoncord_hook::hook(
            image,
            plan.spam_redaction,
            protoncord_hook::detour!(spam_redaction_detour, 2),
        )?;
        let as_slices = protoncord_hook::hook(
            image,
            plan.as_slices,
            protoncord_hook::detour!(as_slices_detour, 2),
        )?;
        let timeline_tick = protoncord_hook::hook(
            image,
            plan.timeline_tick,
            protoncord_hook::detour!(timeline_tick_detour, 3),
        )?;
        let update_read_state = protoncord_hook::hook(
            image,
            plan.update_read_state,
            protoncord_hook::detour!(update_read_state_detour, 3),
        )?;
        let update_last_msg = protoncord_hook::hook(
            image,
            plan.update_last_msg,
            protoncord_hook::detour!(update_last_msg_detour, 2),
        )?;
        let update_dm_unread = match plan.update_dm_unread {
            Some(site) => Some(protoncord_hook::hook(
                image,
                site,
                protoncord_hook::detour!(update_dm_unread_detour, 2),
            )?),
            None => None,
        };
        let should_notify = protoncord_hook::hook(
            image,
            plan.should_notify,
            protoncord_hook::detour!(should_notify_detour, 2),
        )?;
        // `should_play_sound` has 13 movable prologue bytes (15 from
        // 2.0.101989, which also saves r14) and clobbers eax immediately
        // (`xor eax, eax`), so use the 12-byte scratch-RAX jump.
        let should_sound = protoncord_hook::hook::hook_with_scratch_rax(
            image,
            plan.should_sound,
            protoncord_hook::detour!(should_sound_detour, 4),
        )?;
        Hooks {
            build_timeline: std::mem::transmute::<usize, BuildTimelineFn>(build_timeline),
            spam_redaction: std::mem::transmute::<usize, SpamRedactionFn>(spam_redaction),
            as_slices: std::mem::transmute::<usize, AsSlicesFn>(as_slices),
            timeline_tick: std::mem::transmute::<usize, TimelineTickFn>(timeline_tick),
            relationship_type: std::mem::transmute::<usize, RelationshipTypeFn>(
                plan.relationship_type,
            ),
            is_user_ignored: std::mem::transmute::<usize, IsUserIgnoredFn>(plan.is_user_ignored),
            get_message: std::mem::transmute::<usize, GetMessageFn>(plan.get_message),
            update_read_state: std::mem::transmute::<usize, UpdateReadStateFn>(update_read_state),
            update_last_msg: std::mem::transmute::<usize, UpdateLastMsgFn>(update_last_msg),
            update_dm_unread: update_dm_unread.map(|original| std::mem::transmute::<usize, UpdateDmUnreadFn>(original)),
            should_notify: std::mem::transmute::<usize, ShouldNotifyFn>(should_notify),
            should_sound: std::mem::transmute::<usize, ShouldSoundFn>(should_sound),
            arc_user_bot_offset: plan.arc_user_bot_offset,
            layout: plan.layout,
        }
    };
    HOOKS
        .set(hooks)
        .map_err(|_| "blocked messages hooks installed twice".to_owned())?;
    crate::projection::set_message_layout(plan.layout.msg_author == crate::projection::LAYOUT_V2.author);
    let reply = plan.reply.and_then(|(quote, call_return, store)| {
        // SAFETY: as above; `plan_reply` checked the builder's entry and the
        // one call whose return address routes to the detour.
        let original = unsafe {
            protoncord_hook::hook(image, quote, reply_quote_entry as *const () as usize)?
        };
        REPLY_ORIGINAL.store(original, Ordering::Release);
        REPLY_STORE.store(8 * store, Ordering::Release);
        REPLY_RETURN.store(call_return, Ordering::Release);
        Ok(())
    });
    let _ = REPLY_STATUS.set(reply);
    let group = plan.group.and_then(|step| {
        // SAFETY: as above; `group_step` checked the step's arguments and body.
        let original = unsafe { protoncord_hook::hook(image, step, protoncord_hook::detour!(group_step_detour, 6))? };
        GROUP_ORIGINAL.store(original, Ordering::Release);
        Ok(())
    });
    let _ = GROUP_STATUS.set(group);
    Ok(())
}

/// Whether replies to hidden messages are drawn without their header, or why not.
pub(crate) fn reply_status() -> Option<&'static Result<(), String>> {
    REPLY_STATUS.get()
}

/// Whether replies to hidden messages are grouped as ordinary messages, or why not.
pub(crate) fn group_status() -> Option<&'static Result<(), String>> {
    GROUP_STATUS.get()
}

/// Replaces `owner`'s blocked-message filter configuration.
pub(crate) fn configure(owner: u64, flags: u32, override_users: &[u64]) {
    let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
    if flags & BLOCKED_ACTIVE == 0 {
        owners.remove(&owner);
    } else {
        owners.insert(owner, Config::from_flags(flags, override_users));
    }
    let merged = Config::merge(owners.values());
    drop(owners);

    let changed = {
        let mut slot = ACTIVE_CONFIG.write().unwrap_or_else(PoisonError::into_inner);
        let same = match (slot.as_deref(), merged.as_ref()) {
            (Some(a), Some(b)) => a == b,
            (None, None) => true,
            _ => false,
        };
        if !same {
            *slot = merged.map(Arc::new);
            ACTIVE.store(slot.is_some(), Ordering::Release);
            true
        } else {
            false
        }
    };

    if changed {
        CONFIG_EPOCH.fetch_add(1, Ordering::AcqRel);
        window::refresh();
    }
}

pub(crate) fn revoke(owner: u64) {
    configure(owner, 0, &[]);
}

/// Builds open timelines again, for a filter whose answers changed while
/// its configuration did not (renderers that hide messages).
pub(crate) fn refilter() {
    CONFIG_EPOCH.fetch_add(1, Ordering::AcqRel);
    window::refresh();
}

/// Whether the timeline filter's hooks are in.
pub(crate) fn installed() -> bool {
    HOOKS.get().is_some()
}

/// `User.bot`'s offset in an `ArcInner<User>`, once the hooks are in.
pub(crate) fn arc_user_bot_offset() -> Option<usize> {
    HOOKS.get().map(|hooks| hooks.arc_user_bot_offset)
}

/// Whether the timeline is filtered at all: by this filter or by a
/// renderer that may hide messages.
fn filtering() -> bool {
    ACTIVE.load(Ordering::Acquire) || crate::render::hiding()
}

/// The message Phoenix's store holds, as `MessageStore::get_message`
/// finds it, or null; `None` when that function was not located.
///
/// # Safety
/// `store` must be Phoenix's message store, used on a thread that may read
/// it (such as one applying a gateway dispatch to it).
pub(crate) unsafe fn find_message(store: *const c_void, channel: u64, message: u64) -> Option<*const u8> {
    let hooks = HOOKS.get()?;
    // SAFETY: guaranteed by the caller.
    Some(unsafe { (hooks.get_message)(store, channel, message) })
}

fn active_config() -> Option<Arc<Config>> {
    if !ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    ACTIVE_CONFIG
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

// ---------------------------------------------------------------------------
// Message inspection and filtering logic

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Suppression {
    suppressed: bool,
    hide: bool,
}

impl Suppression {
    const NONE: Self = Self {
        suppressed: false,
        hide: false,
    };
}

/// Returns `true` if a suppressed user's messages should stay visible (collapsed)
/// rather than be hidden completely.
fn keep_suppressed_user(cfg: &Config, user_id: u64) -> bool {
    let overridden = cfg.override_users.contains(&user_id);
    if cfg.default_hide_users {
        overridden
    } else {
        !overridden
    }
}

/// Evaluates a list of user IDs against a relationship oracle `(blocked, ignored)`.
fn evaluate_users(
    cfg: &Config,
    users: &[u64],
    mut relation: impl FnMut(u64) -> (bool, bool),
) -> Suppression {
    let mut suppressed = false;
    let mut hide = false;
    for &uid in users {
        if uid == 0 {
            continue;
        }
        let (blocked, ignored) = relation(uid);
        if blocked || (ignored && cfg.also_hide_ignored) {
            suppressed = true;
            if !keep_suppressed_user(cfg, uid) {
                hide = true;
            }
        }
    }
    Suppression { suppressed, hide }
}

/// Pure decision function matching JS `NoBlockedMessages.shouldKeepMessage`.
/// Returns `(keep_in_stream, is_suppressed)`.
fn decide_message(
    cfg: &Config,
    kind: u8,
    direct: Suppression,
    reply: Suppression,
) -> (bool, bool) {
    if kind == MSG_TYPE_AUTOMOD && cfg.allow_automod {
        return (true, direct.suppressed);
    }
    if direct.suppressed {
        return (!direct.hide, true);
    }
    if reply.suppressed {
        return (!reply.hide, true);
    }
    (true, false)
}

/// Pure decision function matching JS `NoBlockedMessages.disableNotification`.
fn should_suppress_notification(cfg: &Config, keep: bool, suppressed: bool) -> bool {
    !keep || (suppressed && cfg.disable_notifications)
}

unsafe fn read_author_id(layout: MessageLayout, msg: *const u8) -> u64 {
    let arc_user = unsafe { msg.add(layout.msg_author).cast::<*const u8>().read() };
    if arc_user.is_null() {
        return 0;
    }
    unsafe { arc_user.add(layout.arc_user_id).cast::<u64>().read() }
}

unsafe fn read_author_is_bot(hooks: &Hooks, msg: *const u8) -> bool {
    let arc_user = unsafe { msg.add(hooks.layout.msg_author).cast::<*const u8>().read() };
    if arc_user.is_null() {
        return false;
    }
    unsafe { arc_user.add(hooks.arc_user_bot_offset).read() != 0 }
}

/// Reads the referenced message if this message has a non-forward reference
/// (`reference_type == 0`), checking embedded `referenced_message` first and
/// falling back to Phoenix's `MessageStore::get_message`.
unsafe fn resolve_referenced_message(
    hooks: &Hooks,
    store: *const c_void,
    msg: *const u8,
) -> Option<*const u8> {
    let layout = hooks.layout;
    let embedded = match layout.msg_referenced_tag {
        Some(tag_off) => {
            let tag = unsafe { msg.add(tag_off).cast::<u32>().read() };
            if tag == 1 {
                unsafe { msg.add(layout.msg_referenced_msg).cast::<*const u8>().read() }
            } else {
                std::ptr::null()
            }
        }
        None => unsafe { msg.add(layout.msg_referenced_msg).cast::<*const u8>().read() },
    };
    if !embedded.is_null() {
        return Some(embedded);
    }
    unsafe { referenced_in_store(hooks, store, msg) }
}

unsafe fn message_suppression(
    hooks: &Hooks,
    store: *const c_void,
    cfg: &Config,
    msg: *const u8,
) -> Suppression {
    let layout = hooks.layout;
    let mut users = [0u64; 5];
    let mut count = 0usize;

    let author_id = unsafe { read_author_id(layout, msg) };
    if author_id != 0 {
        users[count] = author_id;
        count += 1;
    }

    let interaction = unsafe { msg.add(layout.msg_interaction).cast::<*const u8>().read() };
    if !interaction.is_null() {
        let uid = unsafe { interaction.add(layout.interaction_user_id).cast::<u64>().read() };
        if uid != 0 {
            users[count] = uid;
            count += 1;
        }
    }

    let meta = unsafe { msg.add(layout.msg_interaction_meta).cast::<*const u8>().read() };
    if !meta.is_null() && unsafe { meta.cast::<u32>().read() } != 2 {
        if unsafe { meta.add(OFF_META_USER1_FLAG).read() } != 0 {
            let uid = unsafe { meta.add(OFF_META_USER1_ID).cast::<u64>().read() };
            if uid != 0 {
                users[count] = uid;
                count += 1;
            }
        }
        if unsafe { meta.add(OFF_META_USER2_FLAG).read() } != 0 {
            let uid = unsafe { meta.add(OFF_META_USER2_ID).cast::<u64>().read() };
            if uid != 0 {
                users[count] = uid;
                count += 1;
            }
        }
    }

    // Bot prefix-command replies: if a bot replied to a suppressed user's
    // command message, suppress the bot's response too.
    if unsafe { read_author_is_bot(hooks, msg) }
        && let Some(ref_msg) = unsafe { resolve_referenced_message(hooks, store, msg) }
    {
        let uid = unsafe { read_author_id(layout, ref_msg) };
        if uid != 0 {
            users[count] = uid;
            count += 1;
        }
    }

    evaluate_users(cfg, &users[..count], |uid| {
        let blocked = unsafe { (hooks.relationship_type)(store, uid) == RELATIONSHIP_BLOCKED };
        let ignored = !blocked && unsafe { (hooks.is_user_ignored)(store, uid) != 0 };
        (blocked, ignored)
    })
}

/// Evaluates a Phoenix `Message` pointer against `cfg`, handling thread starter
/// resolution, AutoMod bypass, and replies to blocked/ignored users.
unsafe fn evaluate_message(
    hooks: &Hooks,
    store: *const c_void,
    cfg: &Config,
    msg: *const u8,
) -> (bool, bool) {
    let layout = hooks.layout;
    let raw_kind = unsafe { msg.add(layout.msg_kind).read() };
    let effective = if raw_kind == MSG_TYPE_THREAD_STARTER {
        unsafe { resolve_referenced_message(hooks, store, msg) }.unwrap_or(msg)
    } else {
        msg
    };
    let kind = unsafe { effective.add(layout.msg_kind).read() };
    let direct = unsafe { message_suppression(hooks, store, cfg, effective) };
    let reply = if cfg.hide_blocked_replies && raw_kind != MSG_TYPE_THREAD_STARTER {
        unsafe { resolve_referenced_message(hooks, store, effective) }
            .map(|target| unsafe { message_suppression(hooks, store, cfg, target) })
            .unwrap_or(Suppression::NONE)
    } else {
        Suppression::NONE
    };
    decide_message(cfg, kind, direct, reply)
}

unsafe fn should_disable_notification(store: *const c_void, msg: *const u8) -> bool {
    if store.is_null() || msg.is_null() {
        return false;
    }
    let Some(cfg) = active_config() else {
        return false;
    };
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (keep, suppressed) = unsafe { evaluate_message(hooks, store, &cfg, msg) };
        should_suppress_notification(&cfg, keep, suppressed)
    }))
    .unwrap_or(false)
}

/// Whether plugins' notification rules keep `msg` from `path`.
unsafe fn plugins_mute(path: crate::notifications::Path, msg: *const u8) -> bool {
    if msg.is_null() || !crate::notifications::active() {
        return false;
    }
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    let layout = hooks.layout;
    std::panic::catch_unwind(|| {
        // SAFETY: `msg` is the message Phoenix is deciding about.
        let (author, message, channel) = unsafe {
            (
                read_author_id(layout, msg),
                msg.add(layout.msg_id).cast::<u64>().read(),
                msg.add(layout.msg_channel).cast::<u64>().read(),
            )
        };
        crate::notifications::mutes(path, author, channel, message, crate::events::channel_kind(channel))
    })
    .unwrap_or(false)
}

/// Whether a message stays out of the unread and mention counts.
unsafe fn no_badge(store: *const c_void, msg: *const u8) -> bool {
    unsafe { should_disable_notification(store, msg) || plugins_mute(crate::notifications::Path::Badge, msg) }
}

// ---------------------------------------------------------------------------
// Detours

struct TimelineGuard(Option<TimelineCtx>);

impl Drop for TimelineGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        let _ = TIMELINE_CTX.try_with(|cell| {
            *cell.borrow_mut() = previous;
        });
    }
}

unsafe extern "C" fn build_timeline_detour(
    out: *mut c_void,
    state: *const c_void,
    store: *const c_void,
    tz: *const c_void,
    prev_ptr: *const c_void,
    prev_len: usize,
    dirty: *const c_void,
) -> *mut c_void {
    let original = HOOKS.get().expect("build_timeline original").build_timeline;
    if !filtering() || store.is_null() {
        return unsafe { original(out, state, store, tz, prev_ptr, prev_len, dirty) };
    }
    let previous = TIMELINE_CTX
        .try_with(|cell| {
            cell.borrow_mut().replace(TimelineCtx {
                store,
                armed: false,
                filtered: Vec::new(),
            })
        })
        .ok()
        .flatten();
    let _guard = TimelineGuard(previous);
    unsafe { original(out, state, store, tz, prev_ptr, prev_len, dirty) }
}

unsafe extern "C" fn spam_redaction_detour(store: *const c_void, channel_id: u64) -> u8 {
    if filtering() {
        let _ = TIMELINE_CTX.try_with(|cell| {
            if let Some(ctx) = cell.borrow_mut().as_mut()
                && ctx.store == store
            {
                ctx.armed = true;
            }
        });
    }
    let original = HOOKS.get().expect("spam_redaction original").spam_redaction;
    unsafe { original(store, channel_id) }
}

unsafe extern "C" fn as_slices_detour(
    out: *mut MessageSlices,
    deque: *const c_void,
) -> *mut MessageSlices {
    let hooks = HOOKS.get().expect("as_slices original");
    let ret = unsafe { (hooks.as_slices)(out, deque) };
    if !filtering() || out.is_null() {
        return ret;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = TIMELINE_CTX.try_with(|cell| {
            let mut slot = cell.borrow_mut();
            let Some(ctx) = slot.as_mut() else {
                return;
            };
            if !ctx.armed {
                return;
            }
            // Disarm before evaluating so nested `get_message` lookups never re-enter.
            ctx.armed = false;
            let cfg = active_config();
            let render_hides = crate::render::hiding();
            if cfg.is_none() && !render_hides {
                return;
            }
            let slices = unsafe { *out };
            let first = unsafe { slice_from_ptrs(slices.first_start, slices.first_end) };
            let second = unsafe { slice_from_ptrs(slices.second_start, slices.second_end) };
            let total = first.len() + second.len();
            if total == 0 {
                return;
            }
            ctx.filtered.clear();
            ctx.filtered.reserve(total);
            let mut dropped = 0usize;
            for &entry in first.iter().chain(second.iter()) {
                let arc_msg = entry[0] as *const u8;
                let keep = if arc_msg.is_null() {
                    true
                } else {
                    let msg = unsafe { arc_msg.add(ARC_INNER_HEADER) };
                    cfg.as_ref().is_none_or(|cfg| unsafe { evaluate_message(hooks, ctx.store, cfg, msg) }.0)
                        && !(render_hides && unsafe { crate::render::hidden(msg) })
                };
                if keep {
                    ctx.filtered.push(entry);
                } else {
                    dropped += 1;
                }
            }
            if dropped == 0 {
                ctx.filtered.clear();
                return;
            }
            if ctx.filtered.is_empty() {
                let empty = slices.first_start;
                unsafe {
                    (*out) = MessageSlices {
                        first_start: empty,
                        first_end: empty,
                        second_start: empty,
                        second_end: empty,
                    };
                }
            } else {
                let start = ctx.filtered.as_ptr();
                let end = unsafe { start.add(ctx.filtered.len()) };
                unsafe {
                    (*out) = MessageSlices {
                        first_start: start,
                        first_end: end,
                        second_start: end,
                        second_end: end,
                    };
                }
            }
        });
    }));
    ret
}

unsafe fn slice_from_ptrs<'a>(
    start: *const [usize; 2],
    end: *const [usize; 2],
) -> &'a [[usize; 2]] {
    if start.is_null() || end.is_null() || end <= start {
        return &[];
    }
    let bytes = (end as usize) - (start as usize);
    let len = bytes / size_of::<[usize; 2]>();
    unsafe { std::slice::from_raw_parts(start, len) }
}

unsafe extern "C" fn timeline_tick_detour(
    state: *mut c_void,
    client: *const c_void,
    mut force: u8,
) {
    let epoch = CONFIG_EPOCH.load(Ordering::Acquire);
    if epoch != 0 && !state.is_null() && force == 0 {
        let mut seen = SEEN_EPOCHS.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.len() > 64 {
            seen.clear();
        }
        let key = state as usize;
        if seen.get(&key).copied() != Some(epoch) {
            seen.insert(key, epoch);
            force = 1;
        }
    }
    let original = HOOKS.get().expect("timeline_tick original").timeline_tick;
    unsafe { original(state, client, force) }
}

unsafe extern "C" fn update_read_state_detour(
    store: *mut c_void,
    msg: *const u8,
    mention_kind: u8,
) -> u8 {
    if unsafe { no_badge(store, msg) } {
        return 0;
    }
    let original = HOOKS
        .get()
        .expect("update_read_state original")
        .update_read_state;
    unsafe { original(store, msg, mention_kind) }
}

unsafe extern "C" fn update_last_msg_detour(store: *mut c_void, msg: *const u8) {
    if unsafe { no_badge(store, msg) } {
        return;
    }
    let original = HOOKS
        .get()
        .expect("update_last_msg original")
        .update_last_msg;
    unsafe { original(store, msg) }
}

unsafe extern "C" fn update_dm_unread_detour(store: *mut c_void, msg: *const u8) -> u8 {
    if unsafe { no_badge(store, msg) } {
        return 0;
    }
    let original = HOOKS
        .get()
        .and_then(|hooks| hooks.update_dm_unread)
        .expect("update_dm_unread original");
    unsafe { original(store, msg) }
}

unsafe extern "C" fn should_notify_detour(store: *const c_void, msg: *const u8) -> u8 {
    if unsafe { should_disable_notification(store, msg) } {
        return 0;
    }
    let original = HOOKS.get().expect("should_notify original").should_notify;
    // Plugins' rules are asked only about what Phoenix would show, so a
    // message that never pinged does not count as a conversation's ping.
    match unsafe { original(store, msg) } {
        0 => 0,
        _ if unsafe { plugins_mute(crate::notifications::Path::Notify, msg) } => 0,
        // Replace an allowed desktop notification only after Windows accepts
        // the preview. Sound, badges and other message surfaces are separate.
        _ if unsafe { crate::projection::preview::shown(msg) } => 0,
        shown => shown,
    }
}

unsafe extern "C" fn should_sound_detour(
    store: *const c_void,
    msg: *const u8,
    flag: usize,
    channel_id: u64,
) -> u8 {
    if unsafe { should_disable_notification(store, msg) } {
        return 0;
    }
    let original = HOOKS.get().expect("should_sound original").should_sound;
    match unsafe { original(store, msg, flag, channel_id) } {
        0 => 0,
        _ if unsafe { plugins_mute(crate::notifications::Path::Sound, msg) } => 0,
        played => played,
    }
}

/// The reply header builder's entry. A call from anywhere but the message
/// row goes straight on to the builder. From the row, it asks
/// [`reply_hidden`] about the message and the store (the builder's argument
/// `REPLY_STORE` bytes above the return address); for a reply to a hidden
/// message it gives the row its "no header" value instead of a header.
/// Otherwise the builder runs with its arguments as they came, however
/// many it takes.
#[unsafe(naked)]
unsafe extern "C" fn reply_quote_entry() {
    std::arch::naked_asm!(
        "mov rax, qword ptr [rsp]",
        "cmp rax, qword ptr [rip + {ret}]",
        "jne 2f",
        // Keep the register arguments; four pushes and 0x28 more keep rsp
        // 16-byte aligned at the call, with shadow space.
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "mov rax, qword ptr [rip + {store}]",
        "mov rcx, qword ptr [rsp + 0x10]",
        "mov rdx, qword ptr [rsp + rax + 0x20]",
        "sub rsp, 0x28",
        "call {hidden}",
        "add rsp, 0x28",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "test al, al",
        "jz 2f",
        // -1 first is the row's own "no header" value (see `reply_call_at`).
        "mov qword ptr [rcx], -1",
        "mov rax, rcx",
        "ret",
        "2:",
        "jmp qword ptr [rip + {orig}]",
        ret = sym REPLY_RETURN,
        store = sym REPLY_STORE,
        orig = sym REPLY_ORIGINAL,
        hidden = sym reply_hidden,
    )
}

/// Whether the reply `msg` answers a message the timeline leaves out, so
/// that it is drawn as an ordinary message. Without this, the reply shows a
/// "Blocked message" header pointing at a message that is not there, or
/// quotes a message a plugin hid.
unsafe extern "C" fn reply_hidden(msg: *const u8, store: *const c_void) -> bool {
    if msg.is_null() || store.is_null() {
        return false;
    }
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    // The header is built next, on this thread: tell Secure Messaging which
    // message it quotes, so an envelope there shows opened only as that one.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { note_quoted(hooks, store, msg) }));
    unsafe { reply_target_hidden(hooks, store, msg) }
}

/// Tells `replies` that the header of the reply `msg` is being built, and
/// which messages it may quote: the copy the reply holds, and the message
/// in Phoenix's store, which the header prefers once it is loaded. Only
/// envelopes are kept.
///
/// # Safety
/// `msg` must be a live `Message` and `store` Phoenix's message store.
unsafe fn note_quoted(hooks: &Hooks, store: *const c_void, msg: *const u8) {
    let layout = hooks.layout;
    let reply = unsafe {
        (msg.add(layout.msg_channel).cast::<u64>().read(), msg.add(layout.msg_id).cast::<u64>().read())
    };
    let embedded = match layout.msg_referenced_tag {
        Some(tag_off) if unsafe { msg.add(tag_off).cast::<u32>().read() } != 1 => std::ptr::null(),
        _ => unsafe { msg.add(layout.msg_referenced_msg).cast::<*const u8>().read() },
    };
    let stored = unsafe { referenced_in_store(hooks, store, msg) };
    let quoted = [embedded, stored.unwrap_or(std::ptr::null())]
        .into_iter()
        .filter(|target| !target.is_null())
        .filter_map(|target| {
            // SAFETY: a referenced message is live while the reply is.
            let (channel, id, author, content) = unsafe { crate::projection::message_text(target) }?;
            crate::replies::Quoted::new(channel, id, author, content)
        });
    crate::replies::enter(reply, quoted);
}

/// The message the reply `msg` answers, looked up in Phoenix's store by the
/// IDs of its reference. `None` for a forward or a message not loaded.
///
/// # Safety
/// As [`resolve_referenced_message`].
unsafe fn referenced_in_store(hooks: &Hooks, store: *const c_void, msg: *const u8) -> Option<*const u8> {
    let layout = hooks.layout;
    if let Some(ref_type_off) = layout.msg_reference_type
        && unsafe { msg.add(ref_type_off).read() } != 0
    {
        return None;
    }
    let msg_ref = unsafe { msg.add(layout.msg_reference).cast::<*const u8>().read() };
    if msg_ref.is_null() {
        return None;
    }
    if layout.msg_reference_type.is_none()
        && unsafe { msg_ref.add(OFF_REF_TYPE_OPT_TAG).read() } == 1
        && unsafe { msg_ref.add(OFF_REF_TYPE_OPT_VAL).read() } != 0
    {
        return None;
    }
    let msg_tag = unsafe { msg_ref.add(OFF_REF_MSG_TAG).cast::<u32>().read() };
    let chan_tag = unsafe { msg_ref.add(OFF_REF_CHAN_TAG).cast::<u32>().read() };
    if msg_tag != 1 || chan_tag != 1 {
        return None;
    }
    let message_id = unsafe { msg_ref.add(OFF_REF_MSG_ID).cast::<u64>().read() };
    let channel_id = unsafe { msg_ref.add(OFF_REF_CHAN_ID).cast::<u64>().read() };
    let found = unsafe { (hooks.get_message)(store, channel_id, message_id) };
    (!found.is_null()).then_some(found)
}

/// Whether the reply `msg` answers a message the timeline leaves out: one
/// the filter hides or one a renderer hides.
///
/// # Safety
/// `msg` must be a live `Message` and `store` Phoenix's message store.
unsafe fn reply_target_hidden(hooks: &Hooks, store: *const c_void, msg: *const u8) -> bool {
    let cfg = active_config();
    let render_hides = crate::render::hiding();
    if cfg.is_none() && !render_hides {
        return false;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        resolve_referenced_message(hooks, store, msg).is_some_and(|target| {
            cfg.as_ref().is_some_and(|cfg| !evaluate_message(hooks, store, cfg, target).0)
                || (render_hides && crate::render::hidden_id(target.add(hooks.layout.msg_id).cast::<u64>().read()))
        })
    }))
    .unwrap_or(false)
}

/// The largest `size_of::<Message>()` of the known layouts.
const MAX_MESSAGE_SIZE: usize = 0x2b0;

/// The grouping step's entry. Phoenix starts a new group at every reply,
/// under its header. A reply to a message the timeline leaves out is drawn
/// without that header (see `reply_quote_entry`), so it is grouped as the
/// ordinary message it looks like: the step is shown a copy of it typed as
/// one. Otherwise the author's message after a hidden message would start a
/// group of its own when it answers the hidden one.
unsafe extern "C" fn group_step_detour(
    state: *mut usize,
    msg: *const u8,
    day: usize,
    status: usize,
    fifth: usize,
    sixth: usize,
) -> u8 {
    // SAFETY: set before the hook could route here.
    let original = unsafe { std::mem::transmute::<usize, GroupStepFn>(GROUP_ORIGINAL.load(Ordering::Acquire)) };
    let mut plain = [0u64; MAX_MESSAGE_SIZE / 8];
    if !state.is_null() && !msg.is_null() && unsafe { as_ordinary_message(msg, &mut plain) } {
        let shown = plain.as_ptr().cast::<u8>();
        // SAFETY: the step only reads the message. The copy's pointers are
        // the stored message's, which lives on through the call, and the
        // copy is never dropped.
        let started = unsafe { original(state, shown, day, status, fifth, sixth) };
        // A step that starts a group keeps its message as the group's
        // first, which must be the stored message: the copy dies here.
        // SAFETY: `state` is the step's state, whose first field is that.
        unsafe {
            if state.read() == shown as usize {
                state.write(msg as usize);
            }
        }
        return started;
    }
    unsafe { original(state, msg, day, status, fifth, sixth) }
}

/// Copies the reply `msg` into `plain`, typed as an ordinary message, when
/// the timeline being built leaves out the message it answers. Only inside
/// a filtered timeline build, which gives the store.
unsafe fn as_ordinary_message(msg: *const u8, plain: &mut [u64; MAX_MESSAGE_SIZE / 8]) -> bool {
    if !filtering() {
        return false;
    }
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    let layout = hooks.layout;
    if layout.msg_size > MAX_MESSAGE_SIZE || unsafe { msg.add(layout.msg_kind).read() } != MSG_TYPE_REPLY {
        return false;
    }
    // The filter stays disarmed while the answered message is looked up: a
    // lookup that walks a message deque must not be filtered.
    let Some((store, armed)) = TIMELINE_CTX
        .try_with(|cell| {
            let mut slot = cell.try_borrow_mut().ok()?;
            let ctx = slot.as_mut()?;
            Some((ctx.store, std::mem::replace(&mut ctx.armed, false)))
        })
        .ok()
        .flatten()
    else {
        return false;
    };
    let hidden = unsafe { reply_target_hidden(hooks, store, msg) };
    if armed {
        let _ = TIMELINE_CTX.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && let Some(ctx) = slot.as_mut()
            {
                ctx.armed = true;
            }
        });
    }
    if !hidden {
        return false;
    }
    let bytes = plain.as_mut_ptr().cast::<u8>();
    // SAFETY: `msg` is a whole `Message` of `layout.msg_size` bytes, which
    // `plain` holds; the type byte is inside it.
    unsafe {
        std::ptr::copy_nonoverlapping(msg, bytes, layout.msg_size);
        bytes.add(layout.msg_kind).write(0);
    }
    true
}

/// Message IDs of reply rows, with the filter configuration they were last
/// drawn under.
static REPLY_ROWS: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

/// Whether the message row `this` must be drawn again although its message
/// is unchanged: it is a reply, and the filter changed since it was drawn,
/// so its header may appear or go. Phoenix otherwise keeps a row's last
/// drawing while the message stays the same.
pub(crate) fn should_force_row(this: *const c_void) -> bool {
    let epoch = CONFIG_EPOCH.load(Ordering::Acquire);
    if epoch == 0 || this.is_null() || REPLY_STATUS.get().is_none_or(Result::is_err) {
        return false;
    }
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    let layout = hooks.layout;
    std::panic::catch_unwind(|| {
        // Found by what the row holds, and all of it readable.
        let Some(msg) = crate::projection::row_message(this) else {
            return false;
        };
        if unsafe { msg.add(layout.msg_kind).read() } != MSG_TYPE_REPLY {
            return false;
        }
        let id = unsafe { msg.add(layout.msg_id).cast::<u64>().read() };
        let mut rows = REPLY_ROWS.lock().unwrap_or_else(PoisonError::into_inner);
        if rows.len() > 4096 {
            rows.clear();
        }
        rows.insert(id, epoch) != Some(epoch)
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the locators and plan on the installed Phoenix, mapped without
    /// running any of its code. Skipped where Phoenix is not installed.
    #[test]
    fn plans_the_reply_header_hook_on_installed_phoenix() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::{
            DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW,
        };
        let path = std::env::var_os("PROTONCORD_PHOENIX")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                protoncord_hook::location::installed()
            });
        let Some(path) = path.filter(|path| path.is_file()) else {
            eprintln!("Phoenix is not installed; skipping");
            return;
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: maps and relocates the image without running its code.
        let base = unsafe {
            LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES)
        };
        assert!(!base.is_null());
        // SAFETY: the module stays mapped for the rest of the test process.
        let image = unsafe { Image::at(base as usize) }.unwrap();
        let anchors = settings::Anchors::new(&image, crate::startup::UiFeatures::default());
        let _calls = image.index_calls();
        let sites = find(&anchors);
        let rva = |site: &Site| site.clone().map(|address| address - image.base());
        eprintln!(
            "reply header builder {:x?}, row call {:x?}",
            rva(&sites.reply_quote),
            rva(&sites.reply_call)
        );
        eprintln!(
            "update_read_state {:x?}, update_last_msg {:x?}, update_dm_unread {:x?}",
            rva(&sites.update_read_state),
            rva(&sites.update_last_msg),
            rva(&sites.update_dm_unread)
        );
        let plan = plan(
            &image,
            &sites.spam_redaction,
            &sites.build_timeline,
            &sites.as_slices,
            &sites.timeline_tick,
            &sites.prepare_row,
            &sites.rel_type,
            &sites.is_ignored,
            &sites.update_read_state,
            &sites.update_last_msg,
            &sites.update_dm_unread,
            &sites.should_notify,
            &sites.should_sound,
            &sites.user_serialize,
            &sites.reply_quote,
            &sites.reply_call,
        )
        .unwrap();
        // Every hooked function takes no more arguments than its detour
        // passes on (the hooks refuse it otherwise, at Discord's start).
        for (name, site, passes) in [
            ("build_timeline_items", Some(plan.build_timeline), 7),
            ("spam_redaction", Some(plan.spam_redaction), 2),
            ("as_slices", Some(plan.as_slices), 2),
            ("timeline_tick", Some(plan.timeline_tick), 3),
            ("update_read_state", Some(plan.update_read_state), 3),
            ("update_last_msg", Some(plan.update_last_msg), 2),
            ("update_dm_unread", plan.update_dm_unread, 2),
            ("should_desktop_notify", Some(plan.should_notify), 2),
            ("should_play_sound", Some(plan.should_sound), 4),
        ] {
            let Some(site) = site else { continue };
            let takes = protoncord_hook::arguments::arguments(&image, site).unwrap();
            assert!(takes <= passes, "{name} takes {takes} arguments and its detour passes on {passes}");
        }
        let (quote, call_return, store) = plan.reply.clone().unwrap();
        eprintln!("the reply header builder takes the store as argument {store}");
        assert!(store >= 6, "the store is a stack argument");
        assert_eq!(Ok(quote), sites.reply_quote);
        assert_eq!(Ok(call_return - 5), sites.reply_call);
        // The other caller of the builder is not the row's header call.
        let others: Vec<usize> = image
            .call_references(&[quote])
            .into_iter()
            .map(|(_, site)| site)
            .filter(|&site| site + 5 != call_return)
            .collect();
        assert!(!others.is_empty(), "the builder has a second caller to leave alone");
        assert!(others.iter().all(|&site| reply_call_at(&image, site, quote).is_none()));
    }

    /// As the functions that ask about a message's users do from
    /// 2.0.102220: each user's ID goes to the check of one user.
    #[test]
    fn a_check_of_one_user_is_known_by_the_authors_id() {
        let shape = EitherShape { blocked: 0, ignored: 0, layout: LAYOUT_V2, table: 0, predicate: 0 };
        // mov rsi,rcx; mov rcx,[rdx+0x1d0]; mov rdx,[rcx+0x38]; mov rcx,rsi; call +0
        let author = [
            0x48, 0x89, 0xce, 0x48, 0x8b, 0x8a, 0xd0, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x51, 0x38, 0x48, 0x89,
            0xf1, 0xe8, 0x00, 0x00, 0x00, 0x00,
        ];
        let given_author = |code: &[u8]| {
            let body: Vec<_> = code::instructions(code, 0x1000).collect();
            assert_eq!(body.len(), 5);
            shape.given_author(&body, 4)
        };
        assert!(given_author(&author));
        // The user behind the interaction, another field of the author, and
        // the same fields of something other than the message.
        for (at, other) in [(6, &[0x40, 0x02][..]), (13, &[0x28]), (5, &[0x89])] {
            let mut code = author;
            code[at..at + other.len()].copy_from_slice(other);
            assert!(!given_author(&code), "{at}");
        }
    }

    fn default_cfg() -> Config {
        Config::from_flags(
            BLOCKED_ACTIVE
                | BLOCKED_HIDE_IGNORED
                | BLOCKED_ALLOW_AUTOMOD
                | BLOCKED_DEFAULT_HIDE,
            &[],
        )
    }

    #[test]
    fn default_hides_blocked_and_ignored_and_allows_normal() {
        let cfg = default_cfg();
        let blocked = evaluate_users(&cfg, &[100], |_| (true, false));
        assert_eq!(decide_message(&cfg, 0, blocked, Suppression::NONE), (false, true));
        assert!(should_suppress_notification(&cfg, false, true));

        let ignored = evaluate_users(&cfg, &[200], |_| (false, true));
        assert_eq!(decide_message(&cfg, 0, ignored, Suppression::NONE), (false, true));

        let normal = evaluate_users(&cfg, &[300], |_| (false, false));
        assert_eq!(decide_message(&cfg, 0, normal, Suppression::NONE), (true, false));
        assert!(!should_suppress_notification(&cfg, true, false));
    }

    #[test]
    fn ignored_users_kept_when_also_hide_ignored_is_off() {
        let cfg = Config::from_flags(BLOCKED_ACTIVE | BLOCKED_DEFAULT_HIDE, &[]);
        let ignored = evaluate_users(&cfg, &[200], |_| (false, true));
        assert_eq!(ignored, Suppression::NONE);
        assert_eq!(decide_message(&cfg, 0, ignored, Suppression::NONE), (true, false));
    }

    #[test]
    fn override_users_invert_default_hide_behavior() {
        // Default hide ON, user 100 overridden -> collapsed (kept), user 101 hidden.
        let hide_by_default = Config::from_flags(BLOCKED_ACTIVE | BLOCKED_DEFAULT_HIDE, &[100]);
        let s100 = evaluate_users(&hide_by_default, &[100], |_| (true, false));
        let s101 = evaluate_users(&hide_by_default, &[101], |_| (true, false));
        assert_eq!(decide_message(&hide_by_default, 0, s100, Suppression::NONE), (true, true));
        assert_eq!(decide_message(&hide_by_default, 0, s101, Suppression::NONE), (false, true));
        // Collapsed user still gets notifications unless disable_notifications is on.
        assert!(!should_suppress_notification(&hide_by_default, true, true));

        // Default hide OFF, user 100 overridden -> hidden, user 101 collapsed (kept).
        let collapse_by_default =
            Config::from_flags(BLOCKED_ACTIVE | BLOCKED_DISABLE_NOTIFICATIONS, &[100]);
        let s100 = evaluate_users(&collapse_by_default, &[100], |_| (true, false));
        let s101 = evaluate_users(&collapse_by_default, &[101], |_| (true, false));
        assert_eq!(
            decide_message(&collapse_by_default, 0, s100, Suppression::NONE),
            (false, true)
        );
        assert_eq!(
            decide_message(&collapse_by_default, 0, s101, Suppression::NONE),
            (true, true)
        );
        // disable_notifications suppresses even collapsed messages.
        assert!(should_suppress_notification(&collapse_by_default, true, true));
    }

    #[test]
    fn automod_bypass_and_replies_to_blocked() {
        let cfg = Config::from_flags(
            BLOCKED_ACTIVE
                | BLOCKED_HIDE_IGNORED
                | BLOCKED_ALLOW_AUTOMOD
                | BLOCKED_HIDE_REPLIES
                | BLOCKED_DEFAULT_HIDE,
            &[],
        );
        let blocked = evaluate_users(&cfg, &[100], |_| (true, false));
        // AutoMod message (type 24) stays visible when allow_automod is true.
        assert_eq!(
            decide_message(&cfg, MSG_TYPE_AUTOMOD, blocked, Suppression::NONE),
            (true, true)
        );
        // Reply from normal user to blocked user is hidden when hide_blocked_replies is true.
        assert_eq!(
            decide_message(&cfg, 19, Suppression::NONE, blocked),
            (false, true)
        );

        let no_automod = Config::from_flags(
            BLOCKED_ACTIVE | BLOCKED_DEFAULT_HIDE,
            &[],
        );
        assert_eq!(
            decide_message(&no_automod, MSG_TYPE_AUTOMOD, blocked, Suppression::NONE),
            (false, true)
        );
    }

    #[test]
    fn bot_interaction_with_overridden_blocked_user_respects_override() {
        // Bot (999) is not blocked; blocked user (100) is in overrideUsers with default_hide=true.
        // Only the suppressed user (100) should determine `hide`, so it stays collapsed.
        let cfg = Config::from_flags(BLOCKED_ACTIVE | BLOCKED_DEFAULT_HIDE, &[100]);
        let res = evaluate_users(&cfg, &[999, 100], |uid| (uid == 100, false));
        assert_eq!(res, Suppression { suppressed: true, hide: false });
        assert_eq!(decide_message(&cfg, 0, res, Suppression::NONE), (true, true));
    }
}
