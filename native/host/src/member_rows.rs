//! `protoncord.member_list`: plugins change the rows of Phoenix's member list.
//!
//! One function builds the rows of the member list, a role heading or a
//! member: `fn(out, item, index, context, ...)`. It is found from the
//! element IDs it loads, `"member-row-menu-{}-{}-{}"` and
//! `"member-group-label"`. `item` is the row as the list keeps it: a tag
//! (1 for a member), the member's status, whether they are a bot, their user
//! ID, their name as an `Arc<str>` and their name's colour as an
//! `Option<u32>`. `context` holds the server and channel the list is for.
//! The builder only clones what it draws from the item, so a decorated row
//! is drawn by putting other values in the item for the length of the call
//! and Phoenix's own back after it, as `header.rs` does for author lines.
//! From 0.1.0.2498, the new member list draws most member rows itself, from
//! the same items, in a function of its own; that one is hooked the same
//! way. In the lists seen, the old builder still drew the headings it did
//! and the rows with a server tag, a nameplate or a styled name.
//!
//! Each member is described to every decorator once per revision, on worker
//! threads of the host's. A row about to be drawn waits a moment for its
//! answer: 0.1.0.2498 draws a row again only when its member changes, not
//! when the window is drawn again. A row whose answer comes later is drawn
//! as it is, and the window is drawn again, which builds the old builder's
//! rows again in the builds before.
//!
//! The line under a name, a custom status or an activity, is drawn from a
//! pointer in the item to Phoenix's own description of it, which a separate
//! function words. A decorator's line is a description the host makes, a
//! custom status with only text, put in the item for the call the same way.

use crate::{log, member_lists, members, sites::Site, tweaks::Tweak, window};
use iced_x86::{Code, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
use protoncord_hook::{Image, memory};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    sync::{
        Arc, Condvar, LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(crate) const TWEAK: Tweak = Tweak { title: "Member list", sites: &["member_row"], find, check, install };

pub(crate) const ROWS_TWEAK: Tweak = Tweak {
    title: "Member list rows",
    sites: &["member_rows_new", "member_rows_state", "member_rows_model", "member_rows_lookup"],
    find: find_rows,
    check: check_rows,
    install: install_rows,
};

pub(crate) const SUBTITLE_TWEAK: Tweak = Tweak {
    title: "Member list lines",
    sites: &["member_subtitle"],
    find: find_subtitle,
    check: check_subtitle,
    install: install_subtitle,
};

/// Given `(guild, member, channel, json)`, a plugin's answer, if it has one.
pub(crate) type Decorator = Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;

struct Registered {
    owner: u64,
    /// The plugin's ID. Plugins are asked in its order, so what two of them
    /// make of the same line does not depend on which started first.
    plugin: String,
    decorate: Arc<Decorator>,
}

static DECORATORS: RwLock<Vec<Registered>> = RwLock::new(Vec::new());
/// Some decorator is set: the row hook looks at members.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Raised whenever what a decorator answers may have changed.
static EPOCH: AtomicU64 = AtomicU64::new(1);

const ROW_MENU: &[u8] = b"member-row-menu-{}-{}-{}";
const GROUP_LABEL: &[u8] = b"member-group-label";
const ROW_HOST: &[u8] = b"member-row-host-{}-{}";
const GROUP_HOST: &[u8] = b"member-group-host-{}-{}";

/// Where the builder finds what it draws in a member's item.
const OFF_TAG: usize = 0x00; // 1 for a member, 0 for a heading
const OFF_STATUS: usize = 0x01;
const OFF_BOT: usize = 0x02;
const OFF_USER: usize = 0x10;
const OFF_SUBTITLE: usize = 0x50; // a pointer to the line under the name, or null
const OFF_NAME: usize = 0x58; // Arc<str>: pointer, then length
const OFF_COLOR: usize = 0x68; // Option<u32>: a tag dword, then 0x00RRGGBB
const ITEM_SPAN: usize = 0x70;
/// In the context: the server and the channel, each an `Option<u64>`.
const OFF_GUILD: usize = 0x00;
const OFF_CHANNEL: usize = 0x10;

/// The longest name and tag drawn, in bytes.
const MAX_NAME: usize = 128;
const MAX_TAG: usize = 32;
const MAX_TAGS: usize = 4;
const MAX_SUBTITLE: usize = 128;
/// Answers kept; the least recently drawn quarter goes when full.
const MAX_ENTRIES: usize = 4096;
const WORKERS: usize = 2;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// Whether the row builder receives `context` in `r8` (3rd arg, 2.0+) instead
/// of `r9` (4th arg, 0.1.x).
static ROW_CONTEXT_IN_R8: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_decorator(owner: u64, plugin: &str, decorate: Option<Decorator>) {
    let mut decorators = DECORATORS.write().unwrap_or_else(PoisonError::into_inner);
    let had = decorators.iter().any(|entry| entry.owner == owner);
    decorators.retain(|entry| entry.owner != owner);
    let set = decorate.is_some();
    if let Some(decorate) = decorate {
        decorators.push(Registered { owner, plugin: plugin.to_owned(), decorate: Arc::new(decorate) });
        decorators.sort_by(|a, b| a.plugin.cmp(&b.plugin));
    }
    ACTIVE.store(!decorators.is_empty(), Ordering::Release);
    drop(decorators);
    if set {
        member_lists::watch_presences();
        log("members", "INFO", "a plugin decorates the member list");
        if let Err(why) = crate::tweaks::status(TWEAK.title) {
            log("members", "WARN", &format!("the member list cannot be decorated in this Phoenix build: {why}"));
        }
    }
    if had || set {
        forget_all();
    }
}

pub(crate) fn revoke(owner: u64) {
    let had = DECORATORS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|entry| entry.owner == owner);
    if had {
        set_decorator(owner, "", None);
    }
}

/// `owner`'s answers changed: every row shown is asked about again, keeping
/// what it shows until the new answer arrives.
pub(crate) fn refresh(owner: u64) {
    let set = DECORATORS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|entry| entry.owner == owner);
    if set {
        EPOCH.fetch_add(1, Ordering::AcqRel);
        window::refresh();
    }
}

/// The presence or timeout of `users` changed: their rows are drawn again,
/// which asks about them again.
pub(crate) fn changed(users: &[u64]) {
    if users.is_empty() || !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let shown = users.iter().any(|user| cache.users.contains(user));
    drop(cache);
    if shown {
        window::refresh();
    }
}

/// Drops every answer and draws every row again, as Phoenix has it until
/// asked about again.
fn forget_all() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.entries.clear();
    cache.users.clear();
    drop(cache);
    window::refresh();
}

// ---------------------------------------------------------------------------
// Finding the row builder

/// The functions loading the start of `text`.
fn loaders(image: &Image, text: &[u8]) -> HashSet<usize> {
    let targets = image.find_data(text);
    image
        .lea_references(&targets)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowLayout {
    context_in_r8: bool,
    /// From 2.0.101321 the builder is a closure body,
    /// `fn(out, scale: f32, captures)`, and finds the item and the context
    /// through the first two words of its captures.
    captures: bool,
}

fn find_row(image: &Image) -> Site {
    let mut both: Vec<usize> = loaders(image, ROW_MENU).intersection(&loaders(image, GROUP_LABEL)).copied().collect();
    if both.is_empty() {
        both = loaders(image, ROW_HOST).intersection(&loaders(image, GROUP_HOST)).copied().collect();
    }
    both.sort_unstable();
    match both[..] {
        [one] => Ok(one),
        [] => Err("no member row builder".into()),
        _ => Err(format!("{} member row builders", both.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    vec![find_row(image).and_then(|site| row_layout(image, site).map(|_| site))]
}

/// The code at the cached site, as the hook needs it: the cache is of this
/// very build, so a search again would only find the same function.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    row_layout(image, sites[0]).map(|_| ())
}

fn is_slot(instruction: &Instruction, slot: u64) -> bool {
    instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RBP
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == slot
}

fn reads(instruction: &Instruction, base: Register, displacement: u64) -> bool {
    instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == base
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == displacement
}

/// Checks the builder reads the name and its colour where the item is
/// written to and read from: it keeps the item (its second argument) in a
/// callee-saved register and a stack slot, then takes the name at `+0x58`
/// (`lea [item+0x58]` or `mov [item+0x58]; mov [item+0x60]`) and the
/// colour's tag and value at `+0x68` and `+0x6c`.
fn layout_of(body: &[Instruction]) -> Result<RowLayout, String> {
    let (kept, slot) = match item_slot(body) {
        Ok(found) => found,
        Err(why) => return captured_layout(body).ok_or(why),
    };
    let (mut name, mut color) = (false, false);
    for (index, load) in body.iter().enumerate() {
        if load.code() != Code::Mov_r64_rm64 || !is_slot(load, slot) {
            continue;
        }
        let item = load.op0_register();
        let next = |offset: usize| body.get(index + offset);
        if next(1).is_some_and(|lea| lea.code() == Code::Lea_r64_m && reads(lea, item, OFF_NAME as u64))
            || (next(1).is_some_and(|ptr| ptr.code() == Code::Mov_r64_rm64 && reads(ptr, item, OFF_NAME as u64))
                && next(2).is_some_and(|len| len.code() == Code::Mov_r64_rm64 && reads(len, item, OFF_NAME as u64 + 8)))
        {
            name = true;
        }
        if next(1).is_some_and(|tag| tag.code() == Code::Mov_r32_rm32 && reads(tag, item, OFF_COLOR as u64))
            && next(2).is_some_and(|rgb| rgb.code() == Code::Mov_r32_rm32 && reads(rgb, item, OFF_COLOR as u64 + 4))
        {
            color = true;
        }
    }
    if !color {
        color = body.windows(2).any(|pair| {
            pair[0].code() == Code::Mov_r32_rm32
                && reads(&pair[0], kept, OFF_COLOR as u64)
                && pair[1].code() == Code::Mov_r32_rm32
                && reads(&pair[1], kept, OFF_COLOR as u64 + 4)
        });
    }
    let context_in_r8 = body.iter().take(32).any(|instruction| {
        matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::R8
    });
    match (name, color) {
        (true, true) => Ok(RowLayout { context_in_r8, captures: false }),
        (false, _) => Err("the member row builder no longer reads the name where it did".into()),
        (true, false) => Err("the member row builder no longer reads the name colour where it did".into()),
    }
}

/// The layout of a builder that takes its captures as its third argument
/// (2.0.101321): it keeps them in a register, loads the item from their
/// first word and the context from their second, and reads the name at
/// `[item+0x58]`, `[item+0x60]` and its colour at `[item+0x68]`,
/// `[item+0x6c]` from the register it loaded the item into.
fn captured_layout(body: &[Instruction]) -> Option<RowLayout> {
    let register_move = |instruction: &Instruction, from: Register| {
        matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == from
    };
    let head = &body[..body.len().min(48)];
    let (at, captures) = head
        .iter()
        .enumerate()
        .find(|(_, instruction)| register_move(instruction, Register::R8))
        .map(|(at, instruction)| (at, instruction.op0_register()))?;
    let loads = |from: Register, displacement: u64| {
        move |instruction: &&Instruction| instruction.code() == Code::Mov_r64_rm64 && reads(instruction, from, displacement)
    };
    let item = head[at..].iter().find(loads(captures, 0))?.op0_register();
    if matches!(item, Register::RAX | Register::RCX | Register::RDX | Register::R8 | Register::R9 | Register::R10 | Register::R11) {
        return None;
    }
    body.iter().find(loads(captures, 8))?;
    let pair = |code: Code, offset: u64| {
        body.windows(2).any(|pair| {
            pair[0].code() == code
                && reads(&pair[0], item, offset)
                && pair[1].code() == code
                && reads(&pair[1], item, offset + if code == Code::Mov_r64_rm64 { 8 } else { 4 })
        })
    };
    (pair(Code::Mov_r64_rm64, OFF_NAME as u64) && pair(Code::Mov_r32_rm32, OFF_COLOR as u64))
        .then_some(RowLayout { context_in_r8: false, captures: true })
}

/// The callee-saved register and stack slot where the builder keeps its item,
/// its second argument.
fn item_slot(body: &[Instruction]) -> Result<(Register, u64), String> {
    let kept = body
        .iter()
        .take(48)
        .find(|instruction| {
            matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RDX
        })
        .map(Instruction::op0_register)
        .ok_or("the member row builder does not keep its item")?;
    let slot = body
        .iter()
        .find(|instruction| {
            instruction.code() == Code::Mov_rm64_r64
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RBP
                && instruction.op1_register() == kept
        })
        .map(Instruction::memory_displacement64)
        .ok_or_else(|| "the member row builder does not keep its item on the stack".to_owned())?;
    Ok((kept, slot))
}

fn row_layout(image: &Image, function: usize) -> Result<RowLayout, String> {
    layout_of(&crate::code::function(image, function).ok_or("the member row builder is unreadable")?)
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let layout = row_layout(image, sites[0])?;
    ROW_CONTEXT_IN_R8.store(layout.context_in_r8, Ordering::Release);
    let detour = if layout.captures {
        protoncord_hook::detour!(captured_row_detour, 3)
    } else {
        protoncord_hook::detour!(row_detour, 12)
    };
    // SAFETY: the site was checked to be the row builder, and no thread
    // runs it yet.
    let original = unsafe { protoncord_hook::hook(image, sites[0], detour)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

// ---------------------------------------------------------------------------
// The new member list's own rows (0.1.0.2498 and later)

/// The element ID prefix only the new member list's row function loads, with
/// its length byte.
const ROW_TARGET: &[u8] = b"\x0emember-target-";

/// How the new list's row function reaches its item, read from its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowsLayout {
    /// `fn(&Entity, &App) -> &State` for the list's own state.
    state: usize,
    /// The same for the list's model.
    model: usize,
    /// `fn(&Items, key) -> Option<&Item>`: the item for a row's key.
    lookup: usize,
    /// The items are at `[model + items_at] + items_add`.
    items_at: usize,
    items_add: usize,
    /// The server and channel the list is for, in the list's state.
    context: usize,
    /// Whether `arg1` is `&{ list, model }` with `(key, flags, cx)` in
    /// `rdx`/`r8`/`r9` (2.0+, and 2.0.101989 again) instead of
    /// `(list, model, _, _, key, _, _, cx)` (0.1.0.2498).
    indirect: bool,
    /// From 2.0.101652 the row function reads its two entities inline;
    /// `state` and `model` are then both the entity map's lookup. In
    /// 2.0.101652 it is a closure body, `fn(u8, &captures)`; 2.0.101989
    /// takes `indirect`'s arguments again.
    captured: Option<CapturedRows>,
}

/// Where the row function of 2.0.101652 and later finds its entities and
/// key. 2.0.101652's closure body has the captures `{ &handles, &key,
/// &flags, &cx }`; 2.0.101989's function is given `(&handles, key, &flags,
/// cx)`. `handles` are the list's and the model's entity handles, each
/// pointing at the entity's ID (a slot and a version, two `u32`s).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CapturedRows {
    /// `cx` is at `[captures + cx]` (2.0.101652), or with `None` the fourth
    /// argument (2.0.101989); its entity map is at `cx + entities`.
    cx: Option<usize>,
    entities: usize,
    /// The `TypeId`s the list's state and its model are checked against,
    /// through the `dyn Any` method at `type_id_slot` of their vtables.
    state_type: [u8; 16],
    model_type: [u8; 16],
    type_id_slot: usize,
}

/// In the closure's captures: the entity handles, then the key.
const CAPTURED_HANDLES: u64 = 0;
const CAPTURED_KEY: u64 = 8;

static ROWS: OnceLock<RowsLayout> = OnceLock::new();
static ROWS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The new member list's row function, which draws a member's row itself from
/// the same item the old builder is given. It starts by reading its two
/// entities (`call state`, `call model`), finds the item with
/// `lookup([model + at] + add, key)`, tests the item's tag, takes the context
/// at `lea r, [state + context]`, and reads the name, its colour and the line
/// under it at the item's offsets.
fn rows_layout_of(body: &[Instruction]) -> Option<RowsLayout> {
    let head = &body[..body.len().min(64)];
    let calls: Vec<(usize, usize)> = head
        .iter()
        .enumerate()
        .filter(|(_, call)| call.is_call_near())
        .map(|(index, call)| (index, call.near_branch_target() as usize))
        .collect();
    let &(state_at, state) = calls.first()?;
    let &(_, model) = calls.get(1)?;
    let indirect = head[..state_at].iter().any(|load| {
        load.code() == Code::Mov_r64_rm64
            && load.op0_register() == Register::RCX
            && load.op1_kind() == OpKind::Memory
            && load.memory_base() == Register::RCX
            && load.memory_index() == Register::None
            && load.memory_displacement64() == 0
    });
    // `mov rcx, [r + at]; add rcx, add; mov rdx, key; call lookup; test rax, rax`
    let (index, lookup, items_at, items_add) = calls.iter().skip(2).find_map(|&(index, target)| {
        let window = &head[index.checked_sub(3)?..index];
        let field = window.iter().find(|load| {
            load.code() == Code::Mov_r64_rm64
                && load.op0_register() == Register::RCX
                && load.memory_index() == Register::None
                && !matches!(load.memory_base(), Register::RSP | Register::RBP | Register::RIP)
        })?;
        let add = window
            .iter()
            .find(|add| add.code() == Code::Add_rm64_imm8 && add.op0_kind() == OpKind::Register && add.op0_register() == Register::RCX)?;
        let tested = head.get(index + 1).is_some_and(|test| test.code() == Code::Test_rm64_r64 && test.op0_register() == Register::RAX);
        tested.then(|| (index, target, field.memory_displacement64() as usize, add.immediate(1) as usize))
    })?;
    // Follow `state` (returned in `rax` by `call state`) through copies to
    // find `lea r, [state + context]`, whether before or after `call lookup`.
    let mut info = InstructionInfoFactory::new();
    let mut state_regs = vec![Register::RAX];
    let mut context = None;
    for instruction in &head[state_at + 1..(index + 16).min(head.len())] {
        if instruction.mnemonic() == Mnemonic::Call {
            state_regs.retain(|reg| {
                !matches!(
                    reg,
                    Register::RAX | Register::RCX | Register::RDX | Register::R8 | Register::R9 | Register::R10 | Register::R11
                )
            });
            continue;
        }
        if instruction.code() == Code::Lea_r64_m
            && instruction.memory_index() == Register::None
            && !instruction.is_ip_rel_memory_operand()
            && state_regs.contains(&instruction.memory_base())
            && let Ok(disp) = usize::try_from(instruction.memory_displacement64())
            && disp > 0
            && disp < 0x1000
        {
            context = Some(disp);
            break;
        }
        let copied = (matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && state_regs.contains(&instruction.op1_register()))
        .then(|| instruction.op0_register());
        for used in info.info(instruction).used_registers() {
            if matches!(
                used.access(),
                OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite
            ) {
                let written = used.register().full_register();
                state_regs.retain(|&reg| reg != written);
            }
        }
        if let Some(dest) = copied {
            state_regs.push(dest);
        }
    }
    let context = context?;
    let reads_item = reads_member_item(body);
    let apart = state != model && lookup != state && lookup != model;
    (reads_item && apart && items_at < 0x1000 && items_add < 0x100 && context < 0x1000).then_some(RowsLayout {
        state,
        model,
        lookup,
        items_at,
        items_add,
        context,
        indirect,
        captured: None,
    })
}

/// Whether the member's own reads are in `body`: the name pair, its colour
/// pair, and the line under it, at the item's offsets.
fn reads_member_item(body: &[Instruction]) -> bool {
    let reads_pair = |code: Code, first: usize, second: usize| {
        body.windows(4).any(|window| {
            window.iter().any(|read| {
                let base = read.memory_base();
                read.code() == code
                    && read.op1_kind() == OpKind::Memory
                    && read.memory_index() == Register::None
                    && read.memory_displacement64() == first as u64
                    && !matches!(base, Register::None | Register::RSP | Register::RBP | Register::RIP)
                    && window.iter().any(|other| {
                        other.code() == code
                            && other.op1_kind() == OpKind::Memory
                            && other.memory_index() == Register::None
                            && other.memory_base() == base
                            && other.memory_displacement64() == second as u64
                    })
            })
        })
    };
    let reads_subtitle_field = body.iter().any(|read| {
        read.code() == Code::Mov_r64_rm64
            && read.op1_kind() == OpKind::Memory
            && read.memory_index() == Register::None
            && read.memory_displacement64() == OFF_SUBTITLE as u64
            && !matches!(read.memory_base(), Register::None | Register::RSP | Register::RBP | Register::RIP)
    });
    reads_pair(Code::Mov_r64_rm64, OFF_NAME, OFF_NAME + 8) && reads_pair(Code::Mov_r32_rm32, OFF_COLOR, OFF_COLOR + 4) && reads_subtitle_field
}

/// The layout of the new list's row function as either shape reads it.
fn rows_layout(image: &Image, body: &[Instruction]) -> Option<RowsLayout> {
    rows_layout_of(body).or_else(|| captured_rows_layout_of(image, body))
}

/// Whether `instruction` is `mov dst, [base + displacement]` (64-bit).
fn loads(instruction: &Instruction, base: Register, displacement: u64) -> bool {
    instruction.code() == Code::Mov_r64_rm64 && reads(instruction, base, displacement)
}

/// The row function of 2.0.101652 and later, which reads the list's and the
/// model's entities inline, each with the entity map's lookup
/// `lookup(&map, slot, version) -> (data, vtable)` (`mov edx, [id]; mov r8d,
/// [id+4]`, the map at `lea r, [cx + entities]`) and a `TypeId` check
/// (`mov rax, [vtable + slot]`, then `pcmpeqb` with the type's ID), then
/// finds the item with `lookup([model + at] + add, key)`, tests it, and
/// takes the context at `lea r, [state + context]` (2.0.102047: `mov r,
/// state; add r, context`), which it is checked to copy the server and the
/// channel from: word by word, or with the rest of it, 16 bytes at a time
/// (2.0.102306).
///
/// 2.0.101652's is a closure body `fn(u8, &captures)`: it keeps its
/// captures (`rdx`) in a register and loads the handles, the key and `cx`
/// from them. 2.0.101989's takes `(&handles, key, &flags, cx)` as 2.0's
/// first builds did: the IDs' pointers are loaded from `[rcx]` and
/// `[rcx + 8]` (2.0.102047: through the frame slot `rcx` is kept in), the
/// key is passed on from `rdx`, and the map is `lea r, [r9 + entities]`.
fn captured_rows_layout_of(image: &Image, body: &[Instruction]) -> Option<RowsLayout> {
    let head = &body[..body.len().min(160)];
    // The entity lookups: calls given an entity's ID in `edx` and `r8d`.
    // Returns where the ID's pointer is read and the register holding it.
    let takes_id = |index: usize| -> Option<(usize, Register)> {
        let from = index.saturating_sub(5);
        let before = &head[from..index];
        let at = before.iter().position(|load| load.code() == Code::Mov_r32_rm32 && load.op0_register() == Register::EDX)?;
        let (slot, version) = (
            &before[at],
            before.iter().find(|load| load.code() == Code::Mov_r32_rm32 && load.op0_register() == Register::R8D)?,
        );
        (slot.memory_index() == Register::None
            && slot.memory_displacement64() == 0
            && reads(version, slot.memory_base(), 4))
        .then_some((from + at, slot.memory_base()))
    };
    let mut lookups = head
        .iter()
        .enumerate()
        .filter(|(_, call)| call.is_call_near())
        .filter_map(|(index, call)| takes_id(index).map(|id| (index, call.near_branch_target() as usize, id)));
    let (first, entity, first_id) = lookups.next()?;
    let (second, again, second_id) = lookups.next()?;
    if again != entity {
        return None;
    }
    // The entity map: `rcx` holds `lea r, [cx + entities]`, `cx` loaded from
    // `[captures + at]` (`Some((captures, at))`) or the fourth argument.
    let map_of = |index: usize| -> Option<(Option<(Register, usize)>, usize)> {
        let mut at = crate::code::last_write(head, index, Register::RCX)?;
        if head[at].mnemonic() == Mnemonic::Mov && head[at].op0_kind() == OpKind::Register && head[at].op1_kind() == OpKind::Register {
            at = crate::code::last_write(head, at, head[at].op1_register())?;
        }
        let lea = &head[at];
        if lea.code() != Code::Lea_r64_m || lea.memory_index() != Register::None || lea.is_ip_rel_memory_operand() {
            return None;
        }
        let entities = lea.memory_displacement64() as usize;
        if crate::code::argument_in(head, at, lea.memory_base()) == Some(Register::R9) {
            return Some((None, entities));
        }
        let cx = &head[crate::code::last_write(head, at, lea.memory_base())?];
        (cx.code() == Code::Mov_r64_rm64 && cx.memory_index() == Register::None && !cx.is_ip_rel_memory_operand())
            .then(|| (Some((cx.memory_base(), cx.memory_displacement64() as usize)), entities))
    };
    let (cx, entities) = map_of(first)?;
    if map_of(second)? != (cx, entities) {
        return None;
    }
    let cx = match cx {
        // 2.0.101652: the captures, first kept from `rdx`, hold the handles
        // and the key too.
        Some((captures, at)) => {
            let kept = head.iter().take(24).find(|instruction| is_register_move(instruction, Register::RDX))?.op0_register();
            let from_captures = |displacement: u64| head.iter().any(|load| loads(load, captures, displacement));
            if captures != kept || !from_captures(CAPTURED_HANDLES) || !from_captures(CAPTURED_KEY) {
                return None;
            }
            Some(at)
        }
        // 2.0.101989: the IDs' pointers are the handles' two words, the
        // first argument's, kept in a register or (2.0.102047) a frame slot.
        None => {
            let from_handles = |(slot_at, id): (usize, Register), displacement: u64| {
                let Some(at) = crate::code::last_write(head, slot_at, id) else { return false };
                let load = &head[at];
                load.code() == Code::Mov_r64_rm64
                    && load.memory_index() == Register::None
                    && load.memory_displacement64() == displacement
                    && crate::code::argument_in_or_slot(body, at, load.memory_base()) == Some(Register::RCX)
            };
            if !from_handles(first_id, 0) || !from_handles(second_id, 8) {
                return None;
            }
            None
        }
    };
    // Each entity's `TypeId` check, between its lookup and the next call.
    let type_check = |index: usize| -> Option<([u8; 16], usize)> {
        let after = &head[index + 1..];
        let end = after.iter().position(|next| next.is_call_near()).unwrap_or(after.len());
        let after = &after[..end];
        let slot = after.iter().take(8).find(|load| load.code() == Code::Mov_r64_rm64 && load.memory_base() == Register::RDX)?;
        let compare = after.iter().find(|compare| compare.code() == Code::Pcmpeqb_xmm_xmmm128 && compare.is_ip_rel_memory_operand())?;
        let id = <[u8; 16]>::try_from(image.read(compare.ip_rel_memory_address() as usize, 16)?).ok()?;
        Some((id, slot.memory_displacement64() as usize))
    };
    let (state_type, type_id_slot) = type_check(first)?;
    let (model_type, model_slot) = type_check(second)?;
    if model_slot != type_id_slot || state_type == model_type {
        return None;
    }
    // `mov rcx, [model + at]; add rcx, add; mov rdx, key; call lookup`, its
    // result tested, the model being what the second lookup returned. In
    // 2.0.101989 the key is the function's own `rdx`, passed on.
    let (lookup, items_at, items_add) = head.iter().enumerate().skip(second + 1).find_map(|(index, call)| {
        if !call.is_call_near() || (cx.is_none() && crate::code::argument_in(head, index, Register::RDX) != Some(Register::RDX)) {
            return None;
        }
        let add_at = crate::code::last_write(head, index, Register::RCX)?;
        let add = &head[add_at];
        if add.code() != Code::Add_rm64_imm8 || add.op0_register() != Register::RCX {
            return None;
        }
        let field = &head[crate::code::last_write(head, add_at, Register::RCX)?];
        if field.code() != Code::Mov_r64_rm64 || field.memory_index() != Register::None {
            return None;
        }
        let model_at = crate::code::last_write(head, index, field.memory_base())?;
        let from_second = is_register_move(&head[model_at], Register::RAX)
            && crate::code::last_write(head, model_at, Register::RAX) == Some(second);
        let tested = head[index + 1..(index + 8).min(head.len())]
            .iter()
            .any(|test| test.code() == Code::Test_rm64_r64 && test.op0_register() == Register::RAX && test.op1_register() == Register::RAX);
        (from_second && tested).then(|| (call.near_branch_target() as usize, field.memory_displacement64() as usize, add.immediate(1) as usize))
    })?;
    // The context: `lea r, [state + context]`, the state kept in a register
    // or a stack slot from the first lookup's result. Up to 2.0.102045 that
    // is just before or after the item's lookup; 2.0.102047 makes it later,
    // where a heading takes it, as `mov r, state; add r, context`.
    let mut info = InstructionInfoFactory::new();
    let mut state_regs = vec![Register::RAX];
    let mut state_slots: Vec<u64> = Vec::new();
    // Where the context is in the state, and where its address is taken.
    let mut context = None;
    for (at, instruction) in head.iter().enumerate().skip(first + 1) {
        if instruction.mnemonic() == Mnemonic::Call {
            state_regs.retain(|reg| !matches!(reg, Register::RAX | Register::RCX | Register::RDX | Register::R8 | Register::R9 | Register::R10 | Register::R11));
            continue;
        }
        if instruction.code() == Code::Lea_r64_m
            && instruction.memory_index() == Register::None
            && !instruction.is_ip_rel_memory_operand()
            && state_regs.contains(&instruction.memory_base())
        {
            context = usize::try_from(instruction.memory_displacement64()).ok().map(|disp| (disp, at));
            break;
        }
        if matches!(instruction.code(), Code::Add_rm64_imm8 | Code::Add_rm64_imm32)
            && instruction.op0_kind() == OpKind::Register
            && state_regs.contains(&instruction.op0_register())
        {
            context = usize::try_from(instruction.immediate(1)).ok().map(|disp| (disp, at));
            break;
        }
        if instruction.code() == Code::Mov_rm64_r64
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_base() == Register::RBP
            && state_regs.contains(&instruction.op1_register())
        {
            state_slots.push(instruction.memory_displacement64());
        }
        let copied = match instruction.code() {
            Code::Mov_r64_rm64 | Code::Mov_rm64_r64
                if instruction.op0_kind() == OpKind::Register
                    && instruction.op1_kind() == OpKind::Register
                    && state_regs.contains(&instruction.op1_register()) =>
            {
                Some(instruction.op0_register())
            }
            Code::Mov_r64_rm64 if is_slot_of(instruction, &state_slots) => Some(instruction.op0_register()),
            _ => None,
        };
        for used in info.info(instruction).used_registers() {
            if matches!(used.access(), OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite) {
                let written = used.register().full_register();
                state_regs.retain(|&reg| reg != written);
            }
        }
        if let Some(dest) = copied {
            state_regs.push(dest);
        }
    }
    let (context, taken) = context.filter(|&(context, _)| context > 0 && context < 0x1000)?;
    let apart = lookup != entity;
    let near = cx.is_none_or(|cx| cx < 0x100);
    let copied = copies_context(body, context) || copies_whole_context(body, taken);
    let checked = reads_member_item(body) && copied;
    (checked && apart && items_at < 0x1000 && items_add < 0x100 && near && entities < 0x1000).then_some(RowsLayout {
        state: entity,
        model: entity,
        lookup,
        items_at,
        items_add,
        context,
        // 2.0.101989 is given the handles, the key and `cx` as arguments.
        indirect: cx.is_none(),
        captured: Some(CapturedRows { cx, entities, state_type, model_type, type_id_slot }),
    })
}

/// Whether `instruction` is `mov r64, from`.
fn is_register_move(instruction: &Instruction, from: Register) -> bool {
    matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
        && instruction.op0_kind() == OpKind::Register
        && instruction.op1_kind() == OpKind::Register
        && instruction.op1_register() == from
}

fn is_slot_of(instruction: &Instruction, slots: &[u64]) -> bool {
    instruction.op1_kind() == OpKind::Memory
        && instruction.memory_base() == Register::RBP
        && instruction.memory_index() == Register::None
        && slots.contains(&instruction.memory_displacement64())
}

/// Whether the row function copies a member row's context from `[base +
/// context]`: the server and the channel, two `Option<u64>`s read as the
/// host reads them, four words loaded from one base a few instructions
/// apart, the base untouched in between.
fn copies_context(body: &[Instruction], context: usize) -> bool {
    let word_of = |load: &Instruction, displacement: usize| {
        (load.code() == Code::Mov_r64_rm64
            && load.op1_kind() == OpKind::Memory
            && load.memory_index() == Register::None
            && load.memory_displacement64() == displacement as u64
            && !matches!(load.memory_base(), Register::None | Register::RSP | Register::RBP | Register::RIP))
        .then(|| load.memory_base())
    };
    body.iter().enumerate().any(|(at, first)| {
        let Some(base) = word_of(first, context) else { return false };
        let after = &body[at + 1..(at + 12).min(body.len())];
        // A load may overwrite its own base: it still reads the old one.
        let end = after
            .iter()
            .position(|next| next.op0_kind() == OpKind::Register && next.op0_register().full_register() == base)
            .map_or(after.len(), |written| written + 1);
        [8, 0x10, 0x18].into_iter().all(|step| after[..end].iter().any(|load| word_of(load, context + step) == Some(base)))
    })
}

/// Whether the row function copies a member row's context whole through the
/// address `body[taken]` leaves in a register, as 2.0.102306 does: its first
/// two 16-byte parts, the server and the channel, each loaded on a way
/// through the code from there that leaves the register as it is.
fn copies_whole_context(body: &[Instruction], taken: usize) -> bool {
    let register = body[taken].op0_register().full_register();
    let mut info = InstructionInfoFactory::new();
    let mut seen = vec![false; body.len()];
    let mut ways = vec![taken + 1];
    let (mut server, mut channel) = (false, false);
    while let Some(at) = ways.pop() {
        if at >= body.len() || std::mem::replace(&mut seen[at], true) {
            continue;
        }
        let instruction = &body[at];
        if matches!(
            instruction.code(),
            Code::Movups_xmm_xmmm128 | Code::Movaps_xmm_xmmm128 | Code::Movdqu_xmm_xmmm128 | Code::Movdqa_xmm_xmmm128
        ) {
            match crate::code::displacement(instruction, register) {
                Some(OFF_GUILD) => server = true,
                Some(OFF_CHANNEL) => channel = true,
                _ => {}
            }
        }
        // A call leaves the registers the convention has it keep.
        let mut lost = instruction.mnemonic() == Mnemonic::Call
            && !matches!(
                register,
                Register::RBX | Register::RSI | Register::RDI | Register::R12 | Register::R13 | Register::R14 | Register::R15
            );
        crate::code::each_written(&mut info, instruction, |written| lost |= written == register);
        if lost {
            continue;
        }
        let flow = instruction.flow_control();
        if matches!(flow, FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch) {
            ways.extend(body.binary_search_by_key(&instruction.near_branch_target(), Instruction::ip).ok());
        }
        if matches!(flow, FlowControl::Next | FlowControl::Call | FlowControl::IndirectCall | FlowControl::ConditionalBranch) {
            ways.push(at + 1);
        }
    }
    server && channel
}

/// The new list's row function and its layout, or `None` in a build
/// without the new list (0.1.0.2208 and earlier), where the old builder
/// draws every row.
fn find_rows_function(image: &Image) -> Result<Option<(usize, RowsLayout)>, String> {
    let mut functions: Vec<usize> = loaders(image, ROW_TARGET).into_iter().collect();
    functions.sort_unstable();
    let function = match functions[..] {
        [one] => one,
        [] => return Ok(None),
        _ => return Err(format!("{} functions draw the new member list's rows", functions.len())),
    };
    let body = crate::code::function(image, function).ok_or("the new member list's row function is unreadable")?;
    let layout = rows_layout(image, &body).ok_or("the new member list's row function no longer reads its item as it did")?;
    Ok(Some((function, layout)))
}

/// The sites of a build without the new list: the image base, where no
/// function starts, so the site cache keeps them like any other.
fn no_rows(image: &Image) -> [usize; 4] {
    [image.base(); 4]
}

fn find_rows(image: &Image) -> Vec<Site> {
    match find_rows_function(image) {
        Ok(Some((function, layout))) => vec![Ok(function), Ok(layout.state), Ok(layout.model), Ok(layout.lookup)],
        Ok(None) => no_rows(image).into_iter().map(Ok).collect(),
        Err(why) => vec![Err(why.clone()), Err(why.clone()), Err(why.clone()), Err(why)],
    }
}

/// The layout the row function at the cached site reads its item with,
/// or `None` for a build without the new list. The cache is of this very
/// build, so the function is not looked for again.
fn cached_rows(image: &Image, sites: &[usize]) -> Result<Option<RowsLayout>, String> {
    if sites[..4] == no_rows(image) {
        return Ok(None);
    }
    let body = crate::code::function(image, sites[0]).ok_or("the new member list's row function is unreadable")?;
    let layout = rows_layout(image, &body).ok_or("the new member list's row function no longer reads its item as it did")?;
    if [layout.state, layout.model, layout.lookup] != sites[1..4] {
        return Err("the new member list's row function moved".into());
    }
    Ok(Some(layout))
}

fn check_rows(image: &Image, sites: &[usize]) -> Result<(), String> {
    cached_rows(image, sites).map(|_| ())
}

unsafe fn install_rows(image: &Image, sites: &[usize]) -> Result<(), String> {
    // Without the new list there is nothing to hook.
    let Some(layout) = cached_rows(image, sites)? else {
        return Ok(());
    };
    let _ = ROWS.set(layout);
    let detour = if layout.indirect {
        protoncord_hook::detour!(rows_detour_indirect, 4)
    } else if layout.captured.is_some() {
        protoncord_hook::detour!(rows_detour_captured, 2)
    } else {
        protoncord_hook::detour!(rows_detour, 8)
    };
    // SAFETY: the site was checked to be the row function, and no thread
    // runs it yet.
    let original = unsafe { protoncord_hook::hook(image, sites[0], detour)? };
    ROWS_ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

type EntityRead = unsafe extern "C" fn(usize, usize) -> usize;
type Lookup = unsafe extern "C" fn(usize, usize) -> usize;
type RowsFn = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize) -> usize;
type RowsIndirectFn = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
type RowsCapturedFn = unsafe extern "C" fn(usize, usize) -> usize;
/// `<dyn Any>::type_id(&self)`, returned through `out`.
type TypeIdFn = unsafe extern "C" fn(*mut [u8; 16], usize);

/// The item and context of the row the new list is about to draw, read as
/// the row function itself is about to read them.
///
/// # Safety
/// The arguments are the row function's own, on Phoenix's UI thread.
unsafe fn rows_item(list: usize, model: usize, key: usize, cx: usize) -> Option<(usize, usize)> {
    let layout = ROWS.get()?;
    // SAFETY: the row function makes these same calls with these same
    // arguments first thing; they only read.
    unsafe {
        let read: EntityRead = std::mem::transmute(layout.state);
        let state = read(list, cx);
        let read: EntityRead = std::mem::transmute(layout.model);
        let model = read(model, cx);
        let items = memory::read_usize(model.checked_add(layout.items_at)?)?.checked_add(layout.items_add)?;
        let lookup: Lookup = std::mem::transmute(layout.lookup);
        let item = lookup(items, key);
        (state != 0 && item != 0).then(|| (item, state + layout.context))
    }
}

unsafe extern "C" fn rows_detour(
    list: usize,
    model: usize,
    c: usize,
    d: usize,
    key: usize,
    f: usize,
    g: usize,
    cx: usize,
) -> usize {
    // SAFETY: set before the hook could run.
    let original: RowsFn = unsafe { std::mem::transmute(ROWS_ORIGINAL.load(Ordering::Acquire)) };
    let swap = if ACTIVE.load(Ordering::Acquire) {
        // SAFETY: the row function's own arguments, on its thread.
        std::panic::catch_unwind(|| unsafe { rows_item(list, model, key, cx) }.and_then(|(item, context)| prepare(item, context)))
            .ok()
            .flatten()
    } else {
        None
    };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(list, model, c, d, key, f, g, cx) };
    drop(swap);
    result
}

unsafe extern "C" fn rows_detour_indirect(handles: usize, key: usize, flags: usize, cx: usize) -> usize {
    // SAFETY: set before the hook could run.
    let original: RowsIndirectFn = unsafe { std::mem::transmute(ROWS_ORIGINAL.load(Ordering::Acquire)) };
    let swap = if ACTIVE.load(Ordering::Acquire) {
        // SAFETY: the row function's own arguments, on its thread.
        std::panic::catch_unwind(|| {
            let list = memory::read_usize(handles)?;
            let model = memory::read_usize(handles.checked_add(8)?)?;
            let found = match ROWS.get()?.captured {
                // 2.0.101989 reads its entities inline, from `cx`'s map.
                Some(shape) if shape.cx.is_none() => unsafe { inline_item(list, model, key, cx.checked_add(shape.entities)?) },
                Some(_) => None,
                None => unsafe { rows_item(list, model, key, cx) },
            };
            found.and_then(|(item, context)| prepare(item, context))
        })
        .ok()
        .flatten()
    } else {
        None
    };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(handles, key, flags, cx) };
    drop(swap);
    result
}

/// The entity whose ID is at `id`, read as the row function of 2.0.101652
/// and later reads it: the entity map's `lookup(&map, slot, version)` gives
/// its data and `dyn Any` vtable, and its `TypeId` must be `expected`.
///
/// # Safety
/// `lookup` is the build's entity map lookup and `map` the map, on Phoenix's
/// UI thread, where the row function is about to make this same call.
unsafe fn captured_entity(lookup: usize, map: usize, id: usize, expected: [u8; 16], type_id_slot: usize) -> Option<usize> {
    let id = memory::read_usize(id)?;
    let (data, vtable): (usize, usize);
    // SAFETY: rsp is aligned for a call on entry to an asm block; the frame
    // gives the shadow space. The lookup returns its pair in rax and rdx.
    unsafe {
        std::arch::asm!(
            "sub rsp, 0x20",
            "call {lookup}",
            "add rsp, 0x20",
            lookup = in(reg) lookup,
            inout("rcx") map => _,
            inout("rdx") (id as u32 as usize) => vtable,
            inout("r8") ((id >> 32) as u32 as usize) => _,
            lateout("rax") data,
            clobber_abi("C"),
        );
    }
    if data == 0 || vtable < 0x10000 {
        return None;
    }
    let method = memory::read_usize(vtable.checked_add(type_id_slot)?)?;
    let mut found = [0u8; 16];
    // SAFETY: the vtable's `type_id`, as the row function calls it.
    unsafe { std::mem::transmute::<usize, TypeIdFn>(method)(&mut found, data) };
    (found == expected).then_some(data)
}

/// The item and context of the row the closure body of 2.0.101652 is about
/// to draw, from its captures.
///
/// # Safety
/// `captures` is the row function's own argument, on Phoenix's UI thread.
unsafe fn captured_item(captures: usize) -> Option<(usize, usize)> {
    let shape = ROWS.get()?.captured?;
    let handles = memory::read_usize(captures.checked_add(CAPTURED_HANDLES as usize)?)?;
    let key = memory::read_usize(memory::read_usize(captures.checked_add(CAPTURED_KEY as usize)?)?)?;
    let map = memory::read_usize(captures.checked_add(shape.cx?)?)?.checked_add(shape.entities)?;
    let list = memory::read_usize(handles)?;
    let model = memory::read_usize(handles.checked_add(8)?)?;
    // SAFETY: as the caller's.
    unsafe { inline_item(list, model, key, map) }
}

/// The item and context of the row the row function of 2.0.101652 and
/// later is about to draw, read as it reads them: `list` and `model` point
/// at the entities' IDs, `map` is the entity map.
///
/// # Safety
/// The values are the row function's own, on Phoenix's UI thread, where it
/// is about to make these same lookups.
unsafe fn inline_item(list: usize, model: usize, key: usize, map: usize) -> Option<(usize, usize)> {
    let layout = ROWS.get()?;
    let shape = layout.captured?;
    // SAFETY: the row function makes these same calls with these same
    // arguments first thing; the lookups only read.
    unsafe {
        let state = captured_entity(layout.state, map, list, shape.state_type, shape.type_id_slot)?;
        let model = captured_entity(layout.model, map, model, shape.model_type, shape.type_id_slot)?;
        let items = memory::read_usize(model.checked_add(layout.items_at)?)?.checked_add(layout.items_add)?;
        let lookup: Lookup = std::mem::transmute(layout.lookup);
        let item = lookup(items, key);
        (item != 0).then(|| (item, state + layout.context))
    }
}

unsafe extern "C" fn rows_detour_captured(flag: usize, captures: usize) -> usize {
    // SAFETY: set before the hook could run.
    let original: RowsCapturedFn = unsafe { std::mem::transmute(ROWS_ORIGINAL.load(Ordering::Acquire)) };
    let swap = if ACTIVE.load(Ordering::Acquire) {
        // SAFETY: the row function's own argument, on its thread.
        std::panic::catch_unwind(|| unsafe { captured_item(captures) }.and_then(|(item, context)| prepare(item, context)))
            .ok()
            .flatten()
    } else {
        None
    };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(flag, captures) };
    drop(swap);
    result
}

// ---------------------------------------------------------------------------
// Finding the line under a name

/// The start of the text the function that words an activity loads.
const LISTENING: &[u8] = b"Listening to **{name}**";
/// A made line's size in words: more than any build reads of one.
const SUBTITLE_WORDS: usize = 32;

/// Where a build's description of the line under a name keeps what a made
/// one sets, as offsets into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubtitleLayout {
    /// The custom status's emoji: a tag word, `-1` for no custom status and
    /// 2 for one without an emoji.
    emoji: usize,
    /// The custom status's text, an `Option<Arc<str>>`.
    text: usize,
    /// The pointer of the activities' `Vec`; its length follows it.
    activities: usize,
}

static SUBTITLE_LAYOUT: OnceLock<SubtitleLayout> = OnceLock::new();

/// The layout read from the code of the function that draws the line,
/// `fn(out, &line, ..)`. It starts by taking the emoji's tag
/// (`mov r, [rdx + emoji]; cmp r, -1`) and testing the text
/// (`cmp qword [rdx + text], 0`, or from 2.0.101652 `mov r, [rdx + text];
/// test r, r`, with other loads scheduled in between), and words the first
/// activity with `wording(out, activities.ptr, ..)`.
fn subtitle_layout_of(body: &[Instruction], wording: &HashSet<usize>) -> Option<SubtitleLayout> {
    let head = &body[..body.len().min(24)];
    // A load from `[rdx + d]` whose register is then used by `then` within
    // three instructions, untouched in between.
    let loaded_then = |then: &dyn Fn(&Instruction, Register) -> bool| {
        head.iter().enumerate().find_map(|(index, load)| {
            if load.code() != Code::Mov_r64_rm64 {
                return None;
            }
            let register = load.op0_register();
            let displacement = crate::code::displacement(load, Register::RDX)?;
            let after = &head[index + 1..(index + 4).min(head.len())];
            let used = after.iter().position(|next| then(next, register))?;
            let untouched = !after[..used]
                .iter()
                .any(|next| next.op0_kind() == OpKind::Register && next.op0_register().full_register() == register);
            untouched.then_some(displacement)
        })
    };
    let emoji = loaded_then(&|compare, register| {
        compare.code() == Code::Cmp_rm64_imm8
            && compare.op0_kind() == OpKind::Register
            && compare.op0_register() == register
            && compare.immediate(1) as i64 == -1
    })?;
    let text = head
        .iter()
        .find_map(|test| {
            let tested = test.code() == Code::Cmp_rm64_imm8 && test.op0_kind() == OpKind::Memory && test.immediate(1) == 0;
            tested.then(|| crate::code::displacement(test, Register::RDX)).flatten()
        })
        .or_else(|| {
            loaded_then(&|test, register| {
                test.code() == Code::Test_rm64_r64 && test.op0_register() == register && test.op1_register() == register
            })
        })?;
    let call = body
        .iter()
        .position(|call| call.is_call_near() && wording.contains(&(call.near_branch_target() as usize)))?;
    let activities = body[..call].iter().rev().take(8).find_map(|load| {
        let loaded = load.code() == Code::Mov_r64_rm64
            && load.op0_register() == Register::RDX
            && load.op1_kind() == OpKind::Memory
            && load.memory_index() == Register::None
            && !matches!(load.memory_base(), Register::RSP | Register::RBP | Register::RIP);
        loaded.then(|| usize::try_from(load.memory_displacement64()).ok()).flatten()
    })?;
    let fits = |offset: usize, words: usize| offset.is_multiple_of(8) && offset / 8 + words <= SUBTITLE_WORDS;
    let apart = emoji != text && text != activities && emoji != activities;
    (fits(emoji, 1) && fits(text, 2) && fits(activities, 2) && apart).then_some(SubtitleLayout { emoji, text, activities })
}

/// The function that draws the line under a name, and its layout: of the
/// callers of the function that words an activity, the one whose code
/// starts as [`subtitle_layout_of`] reads.
fn find_subtitle_line(image: &Image) -> Result<(usize, SubtitleLayout), String> {
    let wording = loaders(image, LISTENING);
    if wording.is_empty() {
        return Err("no function words an activity".into());
    }
    let targets: Vec<usize> = wording.iter().copied().collect();
    let mut callers: Vec<usize> = image
        .call_references(&targets)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    let found: Vec<(usize, SubtitleLayout)> = callers
        .into_iter()
        .filter_map(|caller| {
            let body = crate::code::function(image, caller)?;
            subtitle_layout_of(&body, &wording).map(|layout| (caller, layout))
        })
        .collect();
    match found[..] {
        [one] => Ok(one),
        [] => Err("no function draws the line under a member's name".into()),
        _ => Err(format!("{} functions draw the line under a member's name", found.len())),
    }
}

/// Checks the row builder takes the line from the item: a load of the item
/// from its slot followed by `mov r, [item + 0x50]`.
fn reads_subtitle(body: &[Instruction]) -> Result<(), String> {
    let (_, slot) = item_slot(body)?;
    let reads_it = body.windows(2).any(|pair| {
        pair[0].code() == Code::Mov_r64_rm64
            && is_slot(&pair[0], slot)
            && pair[1].code() == Code::Mov_r64_rm64
            && reads(&pair[1], pair[0].op0_register(), OFF_SUBTITLE as u64)
    });
    reads_it
        .then_some(())
        .ok_or_else(|| "the member row builder no longer takes the line under the name where it did".into())
}

fn subtitle_site(image: &Image) -> Result<usize, String> {
    let row = find_row(image)?;
    let row_reads = crate::code::function(image, row).is_some_and(|body| reads_subtitle(&body).is_ok());
    if !row_reads && find_rows_function(image)?.is_none() {
        return Err("the member row builder no longer takes the line under the name where it did".into());
    }
    find_subtitle_line(image).map(|(site, _)| site)
}

fn find_subtitle(image: &Image) -> Vec<Site> {
    vec![subtitle_site(image)]
}

fn subtitle_layout(image: &Image, line: usize) -> Result<SubtitleLayout, String> {
    let body = crate::code::function(image, line).ok_or("the function drawing the line under a name is not where it was")?;
    subtitle_layout_of(&body, &loaders(image, LISTENING)).ok_or_else(|| "the line's layout was not read".into())
}

fn check_subtitle(image: &Image, sites: &[usize]) -> Result<(), String> {
    subtitle_layout(image, sites[0]).map(drop)
}

/// Nothing is hooked: the layout is kept for the lines the host makes.
unsafe fn install_subtitle(image: &Image, sites: &[usize]) -> Result<(), String> {
    let _ = SUBTITLE_LAYOUT.set(subtitle_layout(image, sites[0])?);
    Ok(())
}

/// A description of a line under a name that shows just `text`, as a
/// custom status without an emoji, made once for each text and never
/// freed: `None` without a layout for this build, or once `MOST_LINES`
/// texts have lines, so a long session of changing songs cannot grow
/// without end; Phoenix's own line then shows.
fn subtitle_line(text: &str) -> Option<usize> {
    static LINES: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Mutex::default);
    let layout = *SUBTITLE_LAYOUT.get()?;
    let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&line) = lines.get(text) {
        return Some(line);
    }
    if lines.len() >= MOST_LINES {
        return None;
    }
    let line = made_line(layout, text);
    lines.insert(text.to_owned(), line);
    Some(line)
}

/// The most texts given a line under a name of the host's own.
const MOST_LINES: usize = 8192;

fn made_line(layout: SubtitleLayout, text: &str) -> usize {
    let (arc, len) = crate::header::intern_name(text);
    let mut words = Box::new([0u64; SUBTITLE_WORDS]);
    words[layout.emoji / 8] = 2;
    words[layout.text / 8] = arc as u64;
    words[layout.text / 8 + 1] = len as u64;
    // No activities: a `Vec`'s dangling pointer, and a length of 0.
    words[layout.activities / 8] = 8;
    Box::leak(words).as_ptr() as usize
}

// ---------------------------------------------------------------------------
// Asking decorators

/// What a decorator is told about a member, read on the UI thread.
#[derive(Clone, Debug, Default, PartialEq)]
struct Question {
    guild: u64,
    channel: u64,
    user: u64,
    name: String,
    color: Option<u32>,
    /// Phoenix's status for the row: 0 online, 1 idle, 2 do not disturb,
    /// 4 offline.
    status: u8,
    bot: bool,
    author: Option<members::Author>,
    presence: Option<Value>,
    timeout: Option<String>,
}

fn status_name(status: u8) -> &'static str {
    match status {
        0 => "online",
        1 => "idle",
        2 => "dnd",
        4 => "offline",
        _ => "unknown",
    }
}

impl Question {
    fn describe(&self, name: &str) -> String {
        let member = self.author.as_ref().and_then(|author| author.member.as_ref());
        let roles = member.map_or(Value::Null, |member| {
            member
                .roles
                .iter()
                .map(|role| {
                    json!({
                        "id": role.id.to_string(),
                        "name": role.name,
                        "color": (role.color != 0).then(|| format!("#{:06x}", role.color)),
                        "position": role.position,
                        "permissions": role.permissions.to_string(),
                        "hoist": role.hoist,
                        "managed": role.managed,
                        "mentionable": role.mentionable,
                    })
                })
                .collect()
        });
        json!({
            "guild_id": (self.guild != 0).then(|| self.guild.to_string()),
            "channel_id": (self.channel != 0).then(|| self.channel.to_string()),
            "id": self.user.to_string(),
            "name": name,
            "color": self.color.map(|rgb| format!("#{rgb:06x}")),
            "status": status_name(self.status),
            "bot": self.bot,
            "owner": self.author.as_ref().is_some_and(|author| author.owner),
            "roles": roles,
            "permissions": member.map(|member| member.permissions.to_string()),
            "presence": self.presence,
            "communication_disabled_until": self.timeout,
        })
        .to_string()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Output {
    name: Option<String>,
    color: Option<String>,
    tags: Vec<String>,
    subtitle: Option<String>,
}

/// One line of text, without control characters, cut at `max` bytes.
fn line(text: &str, max: usize) -> Option<String> {
    let line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let mut end = line.len().min(max);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    Some(line[..end].to_owned())
}

/// `#rrggbb` as `0xRRGGBB`.
fn parse_color(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#')?;
    (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten()
}

/// What every decorator together made of a row.
#[derive(Clone, Debug, Default, PartialEq)]
struct Decoration {
    /// The name with any tags after it.
    name: Option<String>,
    color: Option<u32>,
    /// The line under the name; empty for none.
    subtitle: Option<String>,
}

/// Asks each decorator in turn, each told the name the one before it left.
/// The first colour given stays, and the last line under the name.
fn combine(question: &Question, decorators: &[Arc<Decorator>]) -> Decoration {
    let mut name = question.name.clone();
    let mut name_changed = false;
    let mut color = None;
    let mut tags = Vec::new();
    let mut subtitle = None;
    for decorate in decorators {
        let json = question.describe(&name);
        let Some(raw) = decorate(question.guild, question.user, question.channel, &json) else { continue };
        let Ok(output) = serde_json::from_str::<Output>(&raw) else { continue };
        if let Some(text) = output.name.as_deref().and_then(|text| line(text, MAX_NAME))
            && text != name
        {
            name = text;
            name_changed = true;
        }
        color = color.or_else(|| output.color.as_deref().and_then(parse_color));
        if let Some(text) = output.subtitle {
            subtitle = Some(line(&text, MAX_SUBTITLE).unwrap_or_default());
        }
        tags.push(output.tags.iter().filter_map(|tag| line(tag, MAX_TAG)).collect());
    }
    let color = color.filter(|&rgb| Some(rgb) != question.color);
    let tags = crate::header::share_tags(&tags, MAX_TAGS);
    let name = (name_changed || !tags.is_empty()).then(|| {
        let mut shown = name;
        for tag in &tags {
            shown.push_str(" · ");
            shown.push_str(tag);
        }
        shown
    });
    Decoration { name, color, subtitle }
}

// ---------------------------------------------------------------------------
// Answers by member

struct Entry {
    revision: u64,
    asked: u64,
    pending: bool,
    drawn: Option<Arc<Drawn>>,
    used: u64,
}

/// A decoration as values Phoenix can be given.
struct Drawn {
    decoration: Decoration,
    /// An interned `ArcInner<str>` of the name, never freed.
    name: Option<(usize, usize)>,
    /// The line under the name to point the item at, never freed; 0 for
    /// none.
    subtitle: Option<usize>,
}

#[derive(Default)]
struct Cache {
    /// By server and user.
    entries: HashMap<(u64, u64), Entry>,
    /// The users with an entry.
    users: HashSet<u64>,
    clock: u64,
}

impl Cache {
    fn make_room(&mut self) {
        if self.entries.len() < MAX_ENTRIES {
            return;
        }
        let mut finished: Vec<(u64, (u64, u64))> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.pending)
            .map(|(key, entry)| (entry.used, *key))
            .collect();
        finished.sort_unstable();
        for (_, key) in finished.into_iter().take(MAX_ENTRIES / 4) {
            self.entries.remove(&key);
        }
        self.users = self.entries.keys().map(|&(_, user)| user).collect();
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

struct Job {
    question: Question,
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
                .name(format!("protoncord-member-list-{index}"))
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

fn answer(job: Job) {
    let decorators: Vec<Arc<Decorator>> = DECORATORS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|entry| Arc::clone(&entry.decorate))
        .collect();
    let decoration = combine(&job.question, &decorators);
    let key = (job.question.guild, job.question.user);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(entry) = cache.entries.get_mut(&key) else { return };
    if entry.revision != job.revision || entry.asked != job.epoch {
        return; // a newer question is out
    }
    entry.pending = false;
    let before = entry.drawn.as_ref().map(|drawn| drawn.decoration.clone()).unwrap_or_default();
    let differs = before != decoration;
    let changed = decoration != Decoration::default();
    let name = decoration.name.as_deref().map(crate::header::intern_name);
    // Without the line's layout for this build, the line is left alone.
    let subtitle = decoration
        .subtitle
        .as_deref()
        .filter(|_| SUBTITLE_LAYOUT.get().is_some())
        .and_then(|text| if text.is_empty() { Some(0) } else { subtitle_line(text) });
    entry.drawn = Some(Arc::new(Drawn { decoration, name, subtitle }));
    drop(cache);
    ANSWERED.notify_all();
    if differs {
        if changed {
            let count = CHANGED.fetch_add(1, Ordering::Relaxed) + 1;
            if count <= 3 || count.is_multiple_of(100) {
                log("members", "INFO", &format!("a plugin decorated a member row ({count} so far)"));
            }
        }
        window::refresh();
    }
}

fn revision_of(question: &Question) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    question.channel.hash(&mut hasher);
    question.name.hash(&mut hasher);
    question.color.hash(&mut hasher);
    question.status.hash(&mut hasher);
    question.bot.hash(&mut hasher);
    question.author.hash(&mut hasher);
    question.presence.as_ref().map(Value::to_string).hash(&mut hasher);
    question.timeout.hash(&mut hasher);
    hasher.finish()
}

/// The decoration for the member `question` is about, asking for one when
/// there is none for its revision and epoch. Called on Phoenix's UI thread.
fn observe(question: Question) -> Option<Arc<Drawn>> {
    let epoch = EPOCH.load(Ordering::Acquire);
    let revision = revision_of(&question);
    let key = (question.guild, question.user);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.clock += 1;
    let clock = cache.clock;
    let (ask, drawn) = match cache.entries.get_mut(&key) {
        Some(entry) if entry.revision == revision => {
            entry.used = clock;
            let ask = entry.asked != epoch && !entry.pending;
            if ask {
                entry.asked = epoch;
                entry.pending = true;
            }
            (ask, entry.drawn.clone())
        }
        Some(entry) => {
            // The member changed: keep what is drawn until the answer.
            let drawn = entry.drawn.clone();
            *entry = Entry { revision, asked: epoch, pending: true, drawn: drawn.clone(), used: clock };
            (true, drawn)
        }
        None => {
            cache.make_room();
            cache.entries.insert(key, Entry { revision, asked: epoch, pending: true, drawn: None, used: clock });
            cache.users.insert(question.user);
            (true, None)
        }
    };
    drop(cache);
    if ask {
        enqueue(Job { question, revision, epoch });
    }
    wait_for(key, revision).unwrap_or(drawn)
}

/// How long a row about to be drawn waits for its member's answer. Phoenix
/// 2498 draws a row again only when its member changes: a redraw of the
/// window reuses the row as it was drawn, so an answer that comes after it
/// would not be seen.
const WAIT: Duration = Duration::from_millis(50);
/// After a wait runs out, rows are drawn without waiting for this long, so
/// a decorator that does not answer slows the list down once, not on every
/// row.
const NO_WAITING: Duration = Duration::from_secs(5);

static ANSWERED: Condvar = Condvar::new();
static GAVE_UP: Mutex<Option<Instant>> = Mutex::new(None);

/// The answer for `key` at `revision`, waiting up to [`WAIT`] for it when it
/// is still to come. `None` when there is none to give: the member changed
/// again, or the wait ran out.
fn wait_for(key: (u64, u64), revision: u64) -> Option<Option<Arc<Drawn>>> {
    let mut gave_up = GAVE_UP.lock().unwrap_or_else(PoisonError::into_inner);
    if gave_up.is_some_and(|at| at.elapsed() < NO_WAITING) {
        return None;
    }
    *gave_up = None;
    drop(gave_up);
    let deadline = Instant::now() + WAIT;
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let entry = cache.entries.get(&key).filter(|entry| entry.revision == revision)?;
        if !entry.pending {
            return Some(entry.drawn.clone());
        }
        let now = Instant::now();
        if now >= deadline {
            *GAVE_UP.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
            return None;
        }
        cache = ANSWERED.wait_timeout(cache, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
    }
}

// ---------------------------------------------------------------------------
// Drawing

fn word(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(usize::from_le_bytes(bytes.get(offset..offset + 8)?.try_into().ok()?))
}

fn dword(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?))
}

/// An `Option<u64>` in `bytes` at `offset`, 0 for `None`.
fn option(bytes: &[u8], offset: usize) -> u64 {
    if bytes.get(offset) == Some(&1) { word(bytes, offset + 8).unwrap_or(0) as u64 } else { 0 }
}

/// What the member row about to be built from `item` shows, read from
/// Phoenix's item and the list's context, and what the host knows of them.
fn question(item: &[u8], context: &[u8]) -> Option<Question> {
    if item.get(OFF_TAG) != Some(&1) {
        return None;
    }
    let user = word(item, OFF_USER)? as u64;
    let (pointer, len) = (word(item, OFF_NAME)?, word(item, OFF_NAME + 8)?);
    if user == 0 || pointer < 0x10000 || len > 1024 {
        return None;
    }
    let name = String::from_utf8(memory::read(pointer + 16, len)?).ok()?;
    let color = (dword(item, OFF_COLOR)? == 1).then(|| dword(item, OFF_COLOR + 4)).flatten().map(|rgb| rgb & 0xff_ffff);
    let guild = option(context, OFF_GUILD);
    let author = (guild != 0).then(|| members::author(guild, user)).flatten();
    Some(Question {
        guild,
        channel: option(context, OFF_CHANNEL),
        user,
        name,
        color,
        status: item[OFF_STATUS],
        bot: item[OFF_BOT] != 0,
        author,
        presence: probe_activities(member_lists::presence(user), item[OFF_STATUS]),
        timeout: (guild != 0).then(|| member_lists::timeout(guild, user).or_else(probe_timeout)).flatten(),
    })
}

/// With `PROTONCORD_PROBE_MEMBER_ACTIVITIES` set to a JSON list of
/// activities, for a check: every member who is not offline is told of
/// those activities in place of their own, as nobody may be made to play or
/// listen to something for real. Nothing is sent.
fn probe_activities(presence: Option<Value>, status: u8) -> Option<Value> {
    static ACTIVITIES: OnceLock<Option<Value>> = OnceLock::new();
    let probe = ACTIVITIES.get_or_init(|| {
        let text = std::env::var("PROTONCORD_PROBE_MEMBER_ACTIVITIES").ok()?;
        let list = serde_json::from_str::<Value>(&text).ok().filter(Value::is_array)?;
        log("members", "INFO", &format!("probe: every member's activities are {list}"));
        Some(list)
    });
    let Some(activities) = probe.as_ref().filter(|_| status != 4) else { return presence };
    let mut presence = presence
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({"status": status_name(status), "client_status": {}}));
    presence["activities"] = activities.clone();
    Some(presence)
}

/// With `PROTONCORD_PROBE_TIMEOUT` set, for a check: every member is told
/// of a timeout ending an hour and a half after the first was asked about,
/// as nobody may be timed out for real.
fn probe_timeout() -> Option<String> {
    static UNTIL: OnceLock<Option<String>> = OnceLock::new();
    UNTIL
        .get_or_init(|| {
            std::env::var_os("PROTONCORD_PROBE_TIMEOUT")?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            let until = iso(now + 90 * 60);
            log("members", "INFO", &format!("probe: every member has a timeout until {until}"));
            Some(until)
        })
        .clone()
}

/// Seconds since 1970 as Discord writes a time.
fn iso(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // Civil from days, Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00", rest / 3600, rest / 60 % 60, rest % 60)
}

/// Phoenix's own values in the item, put back when dropped.
struct Swap {
    item: usize,
    saved: Vec<(usize, [u8; 16], usize)>,
    /// Keeps the interned name alive for the call.
    _drawn: Arc<Drawn>,
}

impl Swap {
    fn put(&mut self, offset: usize, bytes: &[u8]) {
        let at = (self.item + offset) as *mut u8;
        let mut saved = [0u8; 16];
        // SAFETY: the item was read from this thread's builder call and
        // holds `bytes.len()` bytes at `offset` (checked against the
        // builder's code).
        unsafe {
            std::ptr::copy_nonoverlapping(at, saved.as_mut_ptr(), bytes.len());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
        }
        self.saved.push((offset, saved, bytes.len()));
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        for (offset, saved, len) in self.saved.iter().rev() {
            // SAFETY: puts back exactly what `put` took.
            unsafe { std::ptr::copy_nonoverlapping(saved.as_ptr(), (self.item + offset) as *mut u8, *len) };
        }
    }
}

/// Gives the row about to be built from `item` the values its decorators
/// answered. Returns the guard that puts Phoenix's back.
fn prepare(item: usize, context: usize) -> Option<Swap> {
    let bytes = memory::read(item, ITEM_SPAN)?;
    let context_bytes = memory::read(context, 0x20)?;
    let drawn = observe(question(&bytes, &context_bytes)?)?;
    let mut swap = Swap { item, saved: Vec::new(), _drawn: Arc::clone(&drawn) };
    if let Some((arc, len)) = drawn.name {
        let words = [arc.to_le_bytes(), len.to_le_bytes()].concat();
        swap.put(OFF_NAME, &words);
    }
    if let Some(rgb) = drawn.decoration.color {
        let words = [1u32.to_le_bytes(), rgb.to_le_bytes()].concat();
        swap.put(OFF_COLOR, &words);
    }
    if let Some(line) = drawn.subtitle {
        swap.put(OFF_SUBTITLE, &line.to_le_bytes());
    }
    Some(swap)
}

/// Up to 12 arguments: the builder takes 9 or 10, and passing more than it
/// reads only copies words from the caller's frame.
type RowFn = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize) -> usize;

unsafe extern "C" fn row_detour(
    out: usize,
    item: usize,
    index: usize,
    context: usize,
    e: usize,
    f: usize,
    g: usize,
    h: usize,
    i: usize,
    j: usize,
    k: usize,
    l: usize,
) -> usize {
    // SAFETY: set before the hook could run.
    let original: RowFn = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let row_context = if ROW_CONTEXT_IN_R8.load(Ordering::Acquire) { index } else { context };
    let swap = if ACTIVE.load(Ordering::Acquire) {
        std::panic::catch_unwind(|| prepare(item, row_context)).ok().flatten()
    } else {
        None
    };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(out, item, index, context, e, f, g, h, i, j, k, l) };
    drop(swap);
    result
}

/// The builder as a closure body: `fn(out, scale, captures)`, where the
/// captures start with the item and the context. The scale is a float, in
/// `xmm1`, and is passed on as one.
type CapturedRowFn = unsafe extern "C" fn(usize, f32, usize) -> usize;

unsafe extern "C" fn captured_row_detour(out: usize, scale: f32, captures: usize) -> usize {
    // SAFETY: set before the hook could run, from a builder of this shape.
    let original: CapturedRowFn = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let swap = if ACTIVE.load(Ordering::Acquire) {
        std::panic::catch_unwind(|| {
            let item = memory::read_usize(captures)?;
            let context = memory::read_usize(captures + 8)?;
            prepare(item, context)
        })
        .ok()
        .flatten()
    } else {
        None
    };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(out, scale, captures) };
    drop(swap);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked() -> Question {
        Question {
            guild: 9,
            channel: 8,
            user: 7,
            name: "Some One".into(),
            color: Some(0x123456),
            status: 1,
            bot: false,
            author: None,
            presence: Some(json!({"status": "idle", "client_status": {"mobile": "idle"}, "activities": []})),
            timeout: Some("2030-01-01T00:00:00+00:00".into()),
        }
    }

    fn decorator(answer: impl Fn(&Value) -> Option<String> + Send + Sync + 'static) -> Arc<Decorator> {
        Arc::new(Box::new(move |_, _, _, json: &str| answer(&serde_json::from_str(json).unwrap())))
    }

    #[test]
    fn a_decorator_is_told_the_row() {
        let seen = decorator(|json| {
            assert_eq!((&json["guild_id"], &json["channel_id"], &json["id"]), (&"9".into(), &"8".into(), &"7".into()));
            assert_eq!((&json["name"], &json["color"], &json["status"]), (&"Some One".into(), &"#123456".into(), &"idle".into()));
            assert_eq!(json["presence"]["client_status"]["mobile"], "idle");
            assert_eq!(json["communication_disabled_until"], "2030-01-01T00:00:00+00:00");
            assert_eq!((&json["owner"], &json["roles"], &json["permissions"]), (&false.into(), &Value::Null, &Value::Null));
            None
        });
        assert_eq!(combine(&asked(), &[seen]), Decoration::default());
    }

    #[test]
    fn decorators_run_in_turn_and_tags_go_after_the_name() {
        let first = decorator(|_| Some(r##"{"name":"Nick","color":"#ff0000","tags":["MOD"]}"##.into()));
        let second = decorator(|json| {
            assert_eq!(json["name"], "Nick");
            Some(r#"{"tags":["  📱  "]}"#.into())
        });
        let decoration = combine(&asked(), &[first, second]);
        assert_eq!(decoration.name.as_deref(), Some("Nick · MOD · 📱"));
        assert_eq!(decoration.color, Some(0xff0000));
    }

    #[test]
    fn a_pass_or_a_malformed_answer_changes_nothing() {
        let pass = decorator(|_| None);
        let broken = decorator(|_| Some("{".into()));
        let same = decorator(|_| Some(r##"{"name":"Some One","color":"#123456","tags":["", "\n"]}"##.into()));
        assert_eq!(combine(&asked(), &[pass, broken, same]), Decoration::default());
    }

    #[test]
    fn rows_are_read_from_the_item() {
        let mut item = vec![0u8; ITEM_SPAN];
        item[OFF_TAG] = 1;
        item[OFF_STATUS] = 2;
        item[OFF_BOT] = 1;
        item[OFF_USER..OFF_USER + 8].copy_from_slice(&42u64.to_le_bytes());
        let (arc, len) = crate::header::intern_name("Member");
        item[OFF_NAME..OFF_NAME + 8].copy_from_slice(&arc.to_le_bytes());
        item[OFF_NAME + 8..OFF_NAME + 16].copy_from_slice(&len.to_le_bytes());
        item[OFF_COLOR..OFF_COLOR + 4].copy_from_slice(&1u32.to_le_bytes());
        item[OFF_COLOR + 4..OFF_COLOR + 8].copy_from_slice(&0xabcdefu32.to_le_bytes());
        let mut context = vec![0u8; 0x20];
        context[OFF_CHANNEL] = 1;
        context[OFF_CHANNEL + 8..OFF_CHANNEL + 16].copy_from_slice(&5u64.to_le_bytes());
        let question = question(&item, &context).unwrap();
        assert_eq!((question.guild, question.channel, question.user), (0, 5, 42));
        assert_eq!((question.name.as_str(), question.color, question.status, question.bot), ("Member", Some(0xabcdef), 2, true));
        item[OFF_TAG] = 0;
        assert!(super::question(&item, &context).is_none());
    }

    #[test]
    fn the_last_line_under_the_name_answered_wins() {
        let first = decorator(|_| Some(r#"{"subtitle":"Listening to Song"}"#.into()));
        let second = decorator(|_| Some(r#"{"tags":["x"]}"#.into()));
        assert_eq!(combine(&asked(), &[first.clone(), second]).subtitle.as_deref(), Some("Listening to Song"));
        let hide = decorator(|_| Some(r#"{"subtitle":"  "}"#.into()));
        assert_eq!(combine(&asked(), &[first, hide]).subtitle.as_deref(), Some(""));
        let long = decorator(|_| Some(format!(r#"{{"subtitle":"{}"}}"#, "a".repeat(300))));
        assert_eq!(combine(&asked(), &[long]).subtitle.map(|text| text.len()), Some(MAX_SUBTITLE));
    }

    #[test]
    fn a_made_line_is_a_custom_status_with_only_text() {
        let layout = SubtitleLayout { emoji: 0x20, text: 0x48, activities: 0x68 };
        let line = made_line(layout, "Playing Game");
        let words = memory::read(line, SUBTITLE_WORDS * 8).unwrap();
        let (arc, len) = crate::header::intern_name("Playing Game");
        assert_eq!((word(&words, 0x20), word(&words, 0x48), word(&words, 0x50)), (Some(2), Some(arc), Some(len)));
        assert_eq!((word(&words, 0x68), word(&words, 0x70), word(&words, 0x00)), (Some(8), Some(0), Some(0)));
    }

    #[test]
    fn times_are_written_as_discord_does() {
        assert_eq!(iso(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(iso(1_730_000_000), "2024-10-27T03:33:20+00:00");
    }

    #[test]
    fn lines_are_cut() {
        assert_eq!(line("a\nb", 10).as_deref(), Some("a b"));
        assert_eq!(line("ééé", 3).as_deref(), Some("é"));
        assert_eq!(line("  ", 3), None);
    }

    #[test]
    fn finds_the_member_row_in_every_build() {
        let mut paths: Vec<std::path::PathBuf> = protoncord_hook::builds::all()
            .into_iter()
            .filter(|(target, _)| target == "win-x64")
            .map(|(_, path)| path)
            .collect();
        // The older kept builds too, each with its own shape of row function.
        paths.extend(protoncord_hook::builds::windows_history().into_iter().map(|(_, path)| path));
        paths.extend(protoncord_hook::location::installed());
        paths.sort();
        paths.dedup();
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let site = find_row(&image);
            let layout = site.as_ref().ok().map(|&site| row_layout(&image, site));
            eprintln!("{}: {:x?} {layout:?}", path.display(), site.as_ref().map(|site| site - image.base()));
            assert!(matches!(layout, Some(Ok(_))), "{}", path.display());
            let line = subtitle_site(&image).and_then(|site| find_subtitle_line(&image).map(|found| (site, found)));
            eprintln!("{}: line {:x?}", path.display(), line.as_ref().map(|(site, (_, layout))| (site - image.base(), layout)));
            let (site, (_, layout)) = line.unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            check_subtitle(&image, &[site]).unwrap();
            assert!(layout.text > layout.emoji && layout.activities > layout.text, "{}: {layout:?}", path.display());
            // The new member list (0.1.0.2498 on) draws most rows itself.
            let rows = find_rows_function(&image);
            let rows = rows.unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            eprintln!("{}: rows {:x?}", path.display(), rows.as_ref().map(|(site, layout)| (site - image.base(), layout)));
            assert_eq!(rows.is_none(), image.find_data(ROW_TARGET).is_empty(), "{}", path.display());
            // The detour passes on every argument the row function reads.
            if let Some((site, layout)) = rows {
                let passes = if layout.indirect { 4 } else if layout.captured.is_some() { 2 } else { 8 };
                let takes = protoncord_hook::arguments::arguments(&image, site);
                assert!(takes.is_some_and(|takes| takes <= passes), "{}: takes {takes:?}", path.display());
            }
            let sites: Vec<usize> = find_rows(&image).into_iter().map(Result::unwrap).collect();
            check_rows(&image, &sites).unwrap();
        }
    }
}
