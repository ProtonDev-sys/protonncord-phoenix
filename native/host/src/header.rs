//! `protoncord.header`: plugins change the author line of chat messages.
//!
//! Phoenix builds a message's author line (the name, the role dot, the
//! time) in a closure the message header gives the row: `fn(out, env)`,
//! whose `env` holds the header's props, a struct with the name as an
//! `Arc<str>`, the name's colours as an `Option<Vec<Hsla>>` (several make a
//! gradient) and the time as a `String`. The closure only clones these, so
//! a decorated line is drawn by putting other values in the props for the
//! length of the call and Phoenix's own back after it.
//!
//! Each message is described to every decorator once per revision, on
//! worker threads of the host's, as `render.rs` does; a line is drawn as it
//! is until its answer arrives, and then drawn again.

use crate::{code, log, members, render, sites::Site, tweaks::Tweak, window};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, memory};
use serde::Deserialize;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Message headers",
    sites: &["author_line"],
    find,
    check,
    install,
};

/// Given `(channel, message, guild, json)`, a plugin's answer, if it has one.
pub(crate) type Decorator = Box<dyn Fn(u64, u64, u64, &str) -> Option<String> + Send + Sync>;

struct Registered {
    owner: u64,
    /// The plugin's ID. Plugins are asked in its order, so what two of them
    /// make of the same line does not depend on which started first.
    plugin: String,
    decorate: Arc<Decorator>,
}

static DECORATORS: RwLock<Vec<Registered>> = RwLock::new(Vec::new());
/// Some decorator is set: the author line hook looks at messages.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Raised whenever what a decorator answers may have changed.
static EPOCH: AtomicU64 = AtomicU64::new(1);
/// Some row is waiting to draw again.
static REBUILDS: AtomicBool = AtomicBool::new(false);

/// The theme colour of names that have no colour of their own.
const NAME_TOKEN: &str = "text-strong";
/// The longest name, time and tag drawn, in bytes.
const MAX_NAME: usize = 128;
const MAX_TIME: usize = 128;
const MAX_TAG: usize = 32;
const MAX_TAGS: usize = 4;
/// Answers kept; the least recently drawn quarter goes when full.
const MAX_ENTRIES: usize = 1024;
const WORKERS: usize = 2;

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
    if had || set {
        forget_all();
    }
    if set {
        log("header", "INFO", "a plugin decorates message author lines");
        if let Err(why) = crate::tweaks::status(TWEAK.title) {
            log("header", "WARN", &format!("author lines cannot be decorated in this Phoenix build: {why}"));
        }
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

/// `owner`'s answers changed: every line shown is asked about again,
/// keeping what it shows until the new answer arrives.
pub(crate) fn refresh(owner: u64) {
    let set = DECORATORS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|entry| entry.owner == owner);
    if set {
        EPOCH.fetch_add(1, Ordering::AcqRel);
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        let ids: Vec<u64> = cache.entries.keys().copied().collect();
        cache.rebuild.extend(ids);
        REBUILDS.store(!cache.rebuild.is_empty(), Ordering::Release);
        drop(cache);
        window::refresh();
    }
}

/// Drops every answer and draws every line again, as Phoenix has it until
/// asked about again.
fn forget_all() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Cache { entries, rebuild, .. } = &mut *cache;
    rebuild.extend(entries.keys().copied());
    REBUILDS.store(!rebuild.is_empty(), Ordering::Release);
    entries.clear();
    drop(cache);
    window::refresh();
}

// ---------------------------------------------------------------------------
// Finding the author line

/// Where the author line closure finds what it draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The offset in the closure's `env` of the pointer to the props.
    env_props: usize,
    /// Offsets in the props: the name `Arc<str>`, the time `String` and
    /// the name's `Option<Vec<Hsla>>`.
    name: usize,
    time: usize,
    colors: usize,
}

/// The message ID in the props, which every build reads at the same place.
const OFF_PROPS_MESSAGE: usize = 0x1f8;
/// `mov rax,[rcx]; lock inc qword [rax]; jle; mov rdx,[rcx+8]; ret`:
/// `Arc<str>::clone`.
const ARC_STR_CLONE: &[u8] = &[0x48, 0x8b, 0x01, 0xf0, 0x48, 0xff, 0x00, 0x7e, 0x05, 0x48, 0x8b, 0x51, 0x08, 0xc3];

static LAYOUT: OnceLock<Layout> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn find(image: &Image) -> Vec<Site> {
    vec![find_closure(image)]
}

/// The templates of the element IDs `"name-{}"` and `"role-dot-{}"`.
pub(crate) const NAME_ID: &[u8] = b"\x05name-\xc0\x00";
pub(crate) const ROLE_DOT_ID: &[u8] = b"\trole-dot-\xc0\x00";

/// The closure is the function, among those loading the `"name-"` or the
/// `"role-dot-"` element ID template and their callers, that opens with the
/// one-shot gate `mov rax,[rdx]; cmp byte [rax],1` and whose layout can be
/// read. Up to 2.0.102220 the two templates are next to each other; in
/// 2.0.102306 another comes between them. The name is made in a function the
/// closure calls, the role's dot in the closure itself.
fn find_closure(image: &Image) -> Site {
    let mut targets = image.find_data(NAME_ID);
    if targets.is_empty() {
        return Err("no \"name-\" element ID".into());
    }
    targets.extend(image.find_data(ROLE_DOT_ID));
    let loaders: HashSet<usize> = image
        .lea_references(&targets)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    let loader_list: Vec<usize> = loaders.iter().copied().collect();
    let callers: HashSet<usize> = image
        .call_references(&loader_list)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    let mut found: Vec<usize> = loaders
        .union(&callers)
        .copied()
        .filter(|&function| closure_layout(image, function).is_ok())
        .collect();
    found.sort_unstable();
    match found.as_slice() {
        [one] => Ok(*one),
        [] => Err("no author line closure".into()),
        many => Err(format!("{} author line closures", many.len())),
    }
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    closure_layout(image, sites[0]).map(|_| ())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let layout = closure_layout(image, sites[0])?;
    let _ = LAYOUT.set(layout);
    // SAFETY: the site was checked to be the author line closure, and no
    // thread runs it yet.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(closure_detour, 4))? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

fn is_mem(instruction: &Instruction, base: Register, displacement: usize) -> bool {
    instruction.memory_base() == base
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() as usize == displacement
}

/// The `lea reg, [base + disp]` that last set `reg` before the call at
/// `index`, if nothing else set it in between.
fn lea_argument(body: &[Instruction], index: usize, register: Register) -> Option<(Register, usize)> {
    for instruction in body[..index].iter().rev().take(12) {
        if instruction.mnemonic() == Mnemonic::Call {
            return None;
        }
        if instruction.op_count() > 0
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().full_register() == register
        {
            return (instruction.code() == Code::Lea_r64_m
                && instruction.memory_index() == Register::None
                && !instruction.is_ip_rel_memory_operand())
            .then(|| (instruction.memory_base(), instruction.memory_displacement64() as usize));
        }
    }
    None
}

/// An `Arc<str>` clone inlined at `index` (2.0.101652):
/// `mov r,[base+off]; lock inc qword [r]; jle; mov _,[base+off+8]`.
/// Returns `(base, off)`.
fn inlined_arc_str_clone(body: &[Instruction], index: usize) -> Option<(Register, usize)> {
    let load = &body[index];
    if load.code() != Code::Mov_r64_rm64
        || load.memory_index() != Register::None
        || load.is_ip_rel_memory_operand()
        || matches!(load.memory_base(), Register::None | Register::RSP | Register::RBP)
    {
        return None;
    }
    let (pointer, base, offset) = (load.op0_register(), load.memory_base(), load.memory_displacement64() as usize);
    let after = &body[index + 1..(index + 4).min(body.len())];
    let increment = after.iter().position(|next| {
        next.code() == Code::Inc_rm64 && next.has_lock_prefix() && is_mem(next, pointer, 0)
    })?;
    if after[..increment].iter().any(|next| next.op_count() > 0 && next.op0_kind() == OpKind::Register && next.op0_register().full_register() == pointer) {
        return None;
    }
    let rest = &body[index + 2 + increment..(index + 6 + increment).min(body.len())];
    rest.iter()
        .any(|next| next.code() == Code::Mov_r64_rm64 && is_mem(next, base, offset + 8))
        .then_some((base, offset))
}

/// Whether `function` clones a `String`: it reads the length at
/// `[rdx+0x10]` and allocates it with an alignment of 1.
fn is_string_clone(image: &Image, function: usize) -> bool {
    let Some((start, end)) = image.function(function) else { return false };
    if start != function || end - start > 256 {
        return false;
    }
    let Some(body) = code::function(image, function) else { return false };
    body.iter().take(16).any(|instruction| {
        instruction.code() == Code::Mov_r64_rm64 && is_mem(instruction, Register::RDX, 0x10)
    }) && body.iter().any(|instruction| {
        instruction.code() == Code::Mov_r32_imm32 && instruction.op0_register() == Register::EDX && instruction.immediate32() == 1
    })
}

/// Whether `function` clones a `Vec` of 16-byte, 4-aligned items (`Hsla`):
/// it asks for an allocation of `len` items of 16 bytes aligned to 4.
fn is_hsla_vec_clone(image: &Image, function: usize) -> bool {
    let Some((start, end)) = image.function(function) else { return false };
    if start != function || end - start > 256 {
        return false;
    }
    let Some(body) = code::function(image, function) else { return false };
    body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && is_mem(instruction, Register::RSP, 0x20)
            && instruction.op1_kind() == OpKind::Immediate32to64
            && instruction.immediate(1) == 0x10
    }) && body.iter().any(|instruction| {
        instruction.code() == Code::Mov_r32_imm32 && instruction.op0_register() == Register::R9D && instruction.immediate32() == 4
    })
}

/// Whether `function` clones an `Option<Vec<Hsla>>` whose `None` is a
/// capacity of -1.
fn is_hsla_option_clone(image: &Image, function: usize) -> bool {
    let Some((start, end)) = image.function(function) else { return false };
    if start != function || end - start > 128 {
        return false;
    }
    let Some(body) = code::function(image, function) else { return false };
    body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Cmp && is_mem(instruction, Register::RDX, 0) && instruction.immediate(1) as i64 == -1
    }) && code::calls(&body).iter().any(|call| is_hsla_vec_clone(image, call.target))
}

/// The offsets of the colours cloned in `body`: `lea rdx, [reg + C]` given
/// to an `Option<Vec<Hsla>>` clone, or to a `Vec<Hsla>` clone after
/// `cmp qword [reg + C], -1`.
fn colour_offsets(image: &Image, body: &[Instruction], found: &mut HashSet<usize>) {
    for (index, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() != Mnemonic::Call || instruction.op0_kind() != OpKind::NearBranch64 {
            continue;
        }
        let Some((base, offset)) = lea_argument(body, index, Register::RDX) else { continue };
        let target = instruction.near_branch64() as usize;
        let compared = || {
            body[..index].iter().rev().take(16).any(|earlier| {
                earlier.mnemonic() == Mnemonic::Cmp && is_mem(earlier, base, offset) && earlier.immediate(1) as i64 == -1
            })
        };
        if is_hsla_option_clone(image, target) || (compared() && is_hsla_vec_clone(image, target)) {
            found.insert(offset);
        }
    }
}

/// Reads where the author line closure at `function` finds the name, time
/// and colours, or says why it is not one.
pub(crate) fn closure_layout(image: &Image, function: usize) -> Result<Layout, String> {
    let body = code::function(image, function).ok_or("unreadable")?;
    // `mov rax,[rdx]; cmp byte [rax],1`: the closure runs once.
    let gated = body.iter().take(40).collect::<Vec<_>>().windows(2).any(|pair| {
        pair[0].code() == Code::Mov_r64_rm64
            && pair[0].op0_register() == Register::RAX
            && is_mem(pair[0], Register::RDX, 0)
            && pair[1].code() == Code::Cmp_rm8_imm8
            && is_mem(pair[1], Register::RAX, 0)
            && pair[1].immediate8() == 1
    });
    if !gated {
        return Err("not gated like the author line closure".into());
    }
    // What the prologue loads from `env`, by register.
    let mut env: HashMap<Register, usize> = HashMap::new();
    for instruction in body.iter() {
        if instruction.mnemonic() == Mnemonic::Call {
            break;
        }
        if instruction.code() == Code::Mov_r64_rm64 && instruction.memory_base() == Register::RDX && instruction.memory_index() == Register::None {
            env.insert(instruction.op0_register(), instruction.memory_displacement64() as usize);
        }
    }
    let mut names = Vec::new();
    let mut times = Vec::new();
    for (index, instruction) in body.iter().enumerate() {
        if let Some((base, offset)) = inlined_arc_str_clone(&body, index)
            && let Some(&slot) = env.get(&base)
        {
            names.push((slot, offset));
            continue;
        }
        if instruction.mnemonic() != Mnemonic::Call || instruction.op0_kind() != OpKind::NearBranch64 {
            continue;
        }
        let target = instruction.near_branch64() as usize;
        if image.read(target, ARC_STR_CLONE.len()) == Some(ARC_STR_CLONE) {
            if let Some((base, offset)) = lea_argument(&body, index, Register::RCX)
                && let Some(&slot) = env.get(&base)
            {
                names.push((slot, offset));
            }
        } else if let Some((base, offset)) = lea_argument(&body, index, Register::RDX)
            && let Some(&slot) = env.get(&base)
            && is_string_clone(image, target)
        {
            times.push((slot, offset));
        }
    }
    let &(env_props, name) = names.first().ok_or("no name clone")?;
    let times: HashSet<usize> = times.iter().filter(|(slot, _)| *slot == env_props).map(|(_, offset)| *offset).collect();
    let [time] = times.iter().copied().collect::<Vec<_>>()[..] else {
        return Err(format!("{} time clones", times.len()));
    };
    // The colours are read here, or in a function given the props.
    let mut colours = HashSet::new();
    colour_offsets(image, &body, &mut colours);
    let callees: HashSet<usize> = code::calls(&body).iter().map(|call| call.target).collect();
    for callee in callees {
        if let Some(callee_body) = code::function(image, callee) {
            colour_offsets(image, &callee_body, &mut colours);
        }
    }
    colours.retain(|&offset| offset < name && offset != time);
    let [colors] = colours.iter().copied().collect::<Vec<_>>()[..] else {
        return Err(format!("{} name colour clones", colours.len()));
    };
    let reads_id = body.iter().any(|instruction| {
        instruction.op_count() > 1
            && instruction.op1_kind() == OpKind::Memory
            && instruction.memory_displacement64() as usize == OFF_PROPS_MESSAGE
            && env.get(&instruction.memory_base()) == Some(&env_props)
    });
    if !reads_id {
        return Err("the message ID is not where it was".into());
    }
    Ok(Layout { env_props, name, time, colors })
}

// ---------------------------------------------------------------------------
// The row being drawn

thread_local! {
    /// The chat row Phoenix is drawing on this thread, if any.
    static ROW: Cell<usize> = const { Cell::new(0) };
}

/// Marks the row `this` as being drawn until dropped.
pub(crate) struct RowGuard(usize);

impl RowGuard {
    pub(crate) fn enter(this: *const c_void) -> Self {
        Self(ROW.with(|row| row.replace(this as usize)))
    }
}

impl Drop for RowGuard {
    fn drop(&mut self) {
        ROW.with(|row| row.set(self.0));
    }
}

/// The `Message` of the row being drawn, if it is message `id`.
fn row_message(id: u64) -> Option<*const u8> {
    let row = ROW.with(Cell::get);
    if row < 0x10000 {
        return None;
    }
    let layout = crate::projection::message_layout();
    let msg = crate::projection::row_message(row as *const c_void)?;
    let shown = memory::read_usize(msg as usize + layout.message_id)? as u64;
    (shown == id).then_some(msg)
}

/// Whether the row of `this` must draw again though its message is
/// unchanged.
pub(crate) fn should_force_row(this: *const c_void) -> bool {
    if !REBUILDS.load(Ordering::Acquire) || (this as usize) < 0x10000 {
        return false;
    }
    let layout = crate::projection::message_layout();
    let Some(id) = crate::projection::row_message(this)
        .and_then(|msg| memory::read_usize(msg as usize + layout.message_id))
    else {
        return false;
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let removed = cache.rebuild.remove(&(id as u64));
    if cache.rebuild.is_empty() {
        REBUILDS.store(false, Ordering::Release);
    }
    removed
}

// ---------------------------------------------------------------------------
// What a decorator is told and answers

// Offsets in Phoenix's `Message` that are invariant across V1/V2; the rest
// come from `projection::message_layout()`.
const OFF_GUILD: usize = 0x0; // Option<u64>: tag, then the value at +8
const OFF_WEBHOOK: usize = 0x10; // Option<u64>: tag, then the value at +8
/// Discord's epoch, in milliseconds since 1970.
const DISCORD_EPOCH: u64 = 1_420_070_400_000;

/// What a decorator is told about a message, read on the UI thread.
#[derive(Clone, Debug)]
struct Question {
    message: render::Snapshot,
    guild: u64,
    name: String,
    time: String,
    pinned: bool,
    nonce: Option<u64>,
    webhook: u64,
    /// The name's colour (the first, for a gradient), if it has one.
    color: Option<u32>,
    /// The author in the message's server, if it is in one Phoenix has.
    author: Option<members::Author>,
}

impl Question {
    fn describe(&self, name: &str, time: &str, utc_offset: i32) -> String {
        let mut value: serde_json::Value =
            serde_json::from_str(&self.message.describe(&self.message.content)).unwrap_or_default();
        value["guild_id"] = serde_json::json!((self.guild != 0).then(|| self.guild.to_string()));
        value["name"] = serde_json::json!(name);
        value["time"] = serde_json::json!(time);
        value["pinned"] = serde_json::json!(self.pinned);
        value["nonce"] = serde_json::json!(self.nonce.map(|nonce| nonce.to_string()));
        value["webhook_id"] = serde_json::json!((self.webhook != 0).then(|| self.webhook.to_string()));
        value["utc_offset"] = serde_json::json!(utc_offset);
        value["color"] = serde_json::json!(self.color.map(|rgb| format!("#{rgb:06x}")));
        let member = self.author.as_ref().and_then(|author| author.member.as_ref());
        value["owner"] = serde_json::json!(self.author.as_ref().is_some_and(|author| author.owner));
        value["roles"] = member.map_or(serde_json::Value::Null, |member| {
            member
                .roles
                .iter()
                .map(|role| {
                    serde_json::json!({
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
        value["permissions"] = serde_json::json!(member.map(|member| member.permissions.to_string()));
        value.to_string()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Output {
    name: Option<String>,
    color: Option<String>,
    tags: Vec<String>,
    time: Option<String>,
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

/// What every decorator together made of a line.
#[derive(Clone, Debug, Default, PartialEq)]
struct Decoration {
    name: Option<String>,
    color: Option<u32>,
    /// The time with any tags before it.
    time: Option<String>,
}

/// The tags of every plugin that answered, no word twice and at most `most`:
/// each plugin's first before any plugin's second, so one with many does not
/// push the others' out.
pub(crate) fn share_tags(answers: &[Vec<String>], most: usize) -> Vec<String> {
    let mut shared: Vec<String> = Vec::new();
    let longest = answers.iter().map(Vec::len).max().unwrap_or(0);
    for turn in 0..longest {
        for tag in answers.iter().filter_map(|tags| tags.get(turn)) {
            if shared.len() < most && !shared.iter().any(|known| known.to_lowercase() == tag.to_lowercase()) {
                shared.push(tag.clone());
            }
        }
    }
    shared
}

/// Asks each decorator in turn, each told the name and time the one
/// before it left. The first colour given stays.
fn combine(question: &Question, decorators: &[Arc<Decorator>], utc_offset: i32) -> Decoration {
    let mut name = question.name.clone();
    let mut time = question.time.clone();
    let (mut name_changed, mut time_changed) = (false, false);
    let mut color = None;
    let mut tags = Vec::new();
    for decorate in decorators {
        let json = question.describe(&name, &time, utc_offset);
        let Some(raw) = decorate(question.message.channel, question.message.id, question.guild, &json) else { continue };
        let Ok(output) = serde_json::from_str::<Output>(&raw) else { continue };
        if let Some(text) = output.name.as_deref().and_then(|text| line(text, MAX_NAME))
            && text != name
        {
            name = text;
            name_changed = true;
        }
        if let Some(text) = output.time.as_deref().and_then(|text| line(text, MAX_TIME))
            && text != time
        {
            time = text;
            time_changed = true;
        }
        color = color.or_else(|| output.color.as_deref().and_then(parse_color));
        tags.push(output.tags.iter().filter_map(|tag| line(tag, MAX_TAG)).collect());
    }
    let tags = share_tags(&tags, MAX_TAGS);
    let time = (time_changed || !tags.is_empty()).then(|| {
        let mut shown = String::new();
        for tag in &tags {
            shown.push_str(tag);
            shown.push_str(" · ");
        }
        shown.push_str(&time);
        shown
    });
    Decoration { name: name_changed.then_some(name), color, time }
}

/// A decoration as values Phoenix can be given.
struct Drawn {
    decoration: Decoration,
    /// An interned `ArcInner<str>` of the name, never freed.
    name: Option<(usize, usize)>,
    hsla: Option<[f32; 4]>,
}

impl Drawn {
    fn new(decoration: Decoration) -> Self {
        let name = decoration.name.as_deref().map(intern_name);
        let hsla = decoration.color.map(hsla);
        Self { decoration, name, hsla }
    }
}

/// GPUI's `Hsla` as `0xRRGGBB`.
fn rgb(hsla: [f32; 4]) -> u32 {
    let [h, s, l, _] = hsla.map(|part| if part.is_finite() { part.clamp(0.0, 1.0) } else { 0.0 });
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let channel = |t: f32| {
        let t = t.rem_euclid(1.0);
        let value = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (value * 255.0).round() as u32
    };
    channel(h + 1.0 / 3.0) << 16 | channel(h) << 8 | channel(h - 1.0 / 3.0)
}

/// The first of the name colours in the props bytes, if there are any.
fn name_colour(props: &[u8], offset: usize) -> Option<u32> {
    let (cap, pointer, len) = (word(props, offset)?, word(props, offset + 8)?, word(props, offset + 16)?);
    if cap == usize::MAX || len == 0 || len > 64 {
        return None;
    }
    let bytes = memory::read(pointer, 16)?;
    let parts: [f32; 4] = std::array::from_fn(|index| f32::from_le_bytes(bytes[index * 4..index * 4 + 4].try_into().unwrap_or_default()));
    Some(rgb(parts))
}

/// `0xRRGGBB` as GPUI's `Hsla`, each part in 0..=1.
fn hsla(rgb: u32) -> [f32; 4] {
    let [r, g, b] = [(rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff].map(|part| part as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return [0.0, 0.0, l, 1.0];
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h / 6.0, s, l, 1.0]
}

/// An `Arc<str>` of `text` that is never freed: Phoenix keeps clones of a
/// name it is given, so each name is made once and kept. The map keys borrow
/// directly from the leaked block instead of allocating a duplicate `String`.
pub(crate) fn intern_name(text: &str) -> (usize, usize) {
    static NAMES: LazyLock<Mutex<HashMap<&'static str, usize>>> = LazyLock::new(Mutex::default);
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&arc) = names.get(text) {
        return (arc, text.len());
    }
    let words = 2 + text.len().div_ceil(8);
    let mut block = vec![0u64; words].into_boxed_slice();
    // A strong count no clone and drop can take to zero or past
    // isize::MAX.
    block[0] = 1 << 40;
    block[1] = 1;
    let bytes: &mut [u8] = bytemuck_bytes(&mut block[2..]);
    bytes[..text.len()].copy_from_slice(text.as_bytes());
    let leaked: &'static [u64] = Box::leak(block);
    let arc = leaked.as_ptr() as usize;
    // SAFETY: `text` is valid UTF-8 and was just copied verbatim into `&leaked[2..]`.
    let key: &'static str = unsafe {
        let raw = std::slice::from_raw_parts(leaked[2..].as_ptr().cast::<u8>(), text.len());
        std::str::from_utf8_unchecked(raw)
    };
    names.insert(key, arc);
    (arc, text.len())
}

fn bytemuck_bytes(words: &mut [u64]) -> &mut [u8] {
    // SAFETY: u64 has no padding and any byte pattern is a valid u64.
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), words.len() * 8) }
}

/// The local time zone's offset from UTC at `millis`, in minutes.
fn utc_offset(millis: u64) -> i32 {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(file: *const u64, system: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, utc: *const SystemTime, local: *mut SystemTime) -> i32;
        fn SystemTimeToFileTime(system: *const SystemTime, file: *mut u64) -> i32;
    }
    // 100 ns ticks since 1601.
    let utc_ticks = (millis + 11_644_473_600_000) * 10_000;
    let (mut utc, mut local, mut local_ticks) = (SystemTime::default(), SystemTime::default(), 0u64);
    // SAFETY: plain conversions between owned values.
    let ok = unsafe {
        FileTimeToSystemTime(&utc_ticks, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
            && SystemTimeToFileTime(&local, &mut local_ticks) != 0
    };
    if !ok {
        return 0;
    }
    ((local_ticks as i64 - utc_ticks as i64) / 600_000_000) as i32
}

// ---------------------------------------------------------------------------
// Answers by message

struct Entry {
    revision: u64,
    asked: u64,
    pending: bool,
    drawn: Option<Arc<Drawn>>,
    used: u64,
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
                .name(format!("protoncord-header-{index}"))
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

fn answer(job: Job) {
    let decorators: Vec<Arc<Decorator>> = DECORATORS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|entry| Arc::clone(&entry.decorate))
        .collect();
    let millis = (job.question.message.id >> 22) + DISCORD_EPOCH;
    let decoration = combine(&job.question, &decorators, utc_offset(millis));
    let id = job.question.message.id;
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(entry) = cache.entries.get_mut(&id) else { return };
    if entry.revision != job.revision || entry.asked != job.epoch {
        return; // a newer question is out
    }
    entry.pending = false;
    let before = entry.drawn.as_ref().map(|drawn| drawn.decoration.clone()).unwrap_or_default();
    let redraw = before != decoration;
    let changed = decoration != Decoration::default();
    entry.drawn = Some(Arc::new(Drawn::new(decoration)));
    if redraw {
        cache.rebuild.insert(id);
        REBUILDS.store(true, Ordering::Release);
    }
    drop(cache);
    if redraw {
        if changed {
            let count = CHANGED.fetch_add(1, Ordering::Relaxed) + 1;
            if count <= 3 || count.is_multiple_of(100) {
                log("header", "INFO", &format!("a plugin decorated an author line ({count} so far)"));
            }
        }
        window::refresh();
    }
}

// ---------------------------------------------------------------------------
// Reading Phoenix's props and messages

/// `(cap, ptr, len)` of a `String` or `(ptr, len)` of an `Arc<str>`, read
/// and copied if it looks sound.
fn read_text(pointer: usize, len: usize, max: usize) -> Option<String> {
    if pointer < 0x10000 || len > max {
        return None;
    }
    let bytes = memory::read(pointer, len)?;
    String::from_utf8(bytes).ok()
}

fn word(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(usize::from_le_bytes(bytes.get(offset..offset + 8)?.try_into().ok()?))
}

/// The nonce of the message at `msg`, if it has one that is a number.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message`.
unsafe fn nonce(msg: *const u8) -> Option<u64> {
    let layout = crate::projection::message_layout();
    let bytes = memory::read(msg as usize + layout.nonce, 32)?;
    let [first, second, third, fourth] = [word(&bytes, 0)?, word(&bytes, 8)?, word(&bytes, 16)?, word(&bytes, 24)?];
    if first == usize::MAX {
        return None;
    }
    let digits = |text: Option<String>| {
        text.filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|text| text.parse().ok())
    };
    if first >= 1 << 63 {
        // A variant tag, then its value: the nonce as a `String`
        // `{cap, ptr, len}` (seen as tag 0x8000000000000003), or a number.
        digits(read_text(third, fourth, 24)).or_else(|| (second > 1 << 32).then_some(second as u64))
    } else {
        digits(read_text(second, third, 24))
    }
}

/// What a decorator is told about message `msg`, whose line shows `name`
/// and `time`.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message`.
unsafe fn question(
    msg: *const u8,
    id: u64,
    name: String,
    time: String,
    color: Option<u32>,
    author: Option<members::Author>,
) -> Option<Question> {
    let message = unsafe { render::snapshot(msg, id)? };
    let option = |offset: usize| -> u64 {
        let tag = unsafe { msg.add(offset).cast::<u64>().read() };
        if tag == 1 { unsafe { msg.add(offset + 8).cast::<u64>().read() } } else { 0 }
    };
    let layout = crate::projection::message_layout();
    Some(Question {
        message,
        guild: unsafe { server(msg) }.unwrap_or(0),
        name,
        time,
        pinned: unsafe { msg.add(layout.pinned).read() } == 1,
        nonce: unsafe { nonce(msg) },
        webhook: option(OFF_WEBHOOK),
        color,
        author,
    })
}

/// The server `msg` was sent in: its own `guild_id`, or else its channel's,
/// since messages loaded from history carry none.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message`.
unsafe fn server(msg: *const u8) -> Option<u64> {
    if unsafe { msg.add(OFF_GUILD).cast::<u64>().read() } == 1 {
        return Some(unsafe { msg.add(OFF_GUILD + 8).cast::<u64>().read() }).filter(|&guild| guild != 0);
    }
    let layout = crate::projection::message_layout();
    let channel = unsafe { msg.add(layout.channel_id).cast::<u64>().read() };
    members::server_of(channel)
}

/// The server of `msg` and its author's user ID, for a message in a server.
///
/// # Safety
/// `msg` must point at a live Phoenix `Message`.
unsafe fn author_ids(msg: *const u8) -> Option<(u64, u64)> {
    let guild = unsafe { server(msg) }?;
    let layout = crate::projection::message_layout();
    let user = memory::read_usize(msg as usize + layout.author)
        .and_then(|user| memory::read_usize(user + layout.user_id))?;
    Some((guild, user as u64))
}

/// What Phoenix's client state says of `user` in server `guild`.
fn author_in_server((guild, user): (u64, u64)) -> Option<members::Author> {
    members::author(guild, user)
}

/// A line asked about before Phoenix had loaded its author as a member.
struct Unloaded {
    id: u64,
    author: (u64, u64),
    since: Instant,
}

static UNLOADED: Mutex<Vec<Unloaded>> = Mutex::new(Vec::new());
static WATCHER: OnceLock<()> = OnceLock::new();
/// How long a line waits for its author to load.
const LOAD_WAIT: Duration = Duration::from_secs(60);

/// Draws line `id` again once its author has loaded. Phoenix loads the
/// members of the messages on screen soon after a channel opens, without
/// drawing those rows again, so the line would keep its first answer.
fn await_member(id: u64, author: (u64, u64)) {
    let mut unloaded = UNLOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if unloaded.len() < 512 && !unloaded.iter().any(|line| line.id == id) {
        unloaded.push(Unloaded { id, author, since: Instant::now() });
    }
    drop(unloaded);
    WATCHER.get_or_init(|| {
        let _ = thread::Builder::new()
            .name("protoncord-members".into())
            .stack_size(128 * 1024)
            .spawn(watch_members);
    });
}

fn watch_members() {
    loop {
        thread::sleep(Duration::from_secs(1));
        let waiting = std::mem::take(&mut *UNLOADED.lock().unwrap_or_else(PoisonError::into_inner));
        if waiting.is_empty() {
            continue;
        }
        let (loaded, still): (Vec<Unloaded>, Vec<Unloaded>) = waiting
            .into_iter()
            .partition(|line| author_in_server(line.author).is_some_and(|author| author.member.is_some()));
        UNLOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(still.into_iter().filter(|line| line.since.elapsed() < LOAD_WAIT));
        if loaded.is_empty() {
            continue;
        }
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        for line in loaded {
            if cache.entries.contains_key(&line.id) {
                cache.rebuild.insert(line.id);
            }
        }
        REBUILDS.store(!cache.rebuild.is_empty(), Ordering::Release);
        drop(cache);
        window::refresh();
    }
}

fn fnv(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
}

/// The decoration for message `id`, asking for one when there is none for
/// its revision and epoch. `msg` is its `Message`, when the row drawing it
/// is known. Called on Phoenix's UI thread.
fn observe(id: u64, msg: Option<*const u8>, name: &str, time: &str, color: Option<u32>) -> Option<Arc<Drawn>> {
    let epoch = EPOCH.load(Ordering::Acquire);
    // SAFETY: the row's `Message` lives while the row is drawn.
    let identified = msg.and_then(|msg| unsafe { render::identify(msg) }).filter(|(shown, _)| *shown == id);
    // The author's roles: a line is asked about again once Phoenix loads the
    // member or their roles change.
    // SAFETY: as above.
    let ids = identified.and(msg).and_then(|msg| unsafe { author_ids(msg) });
    let author = ids.and_then(author_in_server);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.clock += 1;
    let clock = cache.clock;
    let Some((_, revision)) = identified else {
        // Without the message no question can be asked; an answer had
        // for it is still good.
        let entry = cache.entries.get_mut(&id)?;
        entry.used = clock;
        return entry.drawn.clone();
    };
    let msg = msg?;
    let layout = crate::projection::message_layout();
    let pinned = unsafe { msg.add(layout.pinned).read() };
    let revision = fnv(fnv(fnv(revision, name.as_bytes()), time.as_bytes()), &[pinned]);
    let revision = fnv(revision, &color.unwrap_or(u32::MAX).to_le_bytes());
    let revision = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        author.hash(&mut hasher);
        fnv(revision, &hasher.finish().to_le_bytes())
    };
    let (ask, drawn) = match cache.entries.get_mut(&id) {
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
            // The message changed: keep what is drawn until the answer.
            let drawn = entry.drawn.clone();
            *entry = Entry { revision, asked: epoch, pending: true, drawn: drawn.clone(), used: clock };
            (true, drawn)
        }
        None => {
            cache.make_room();
            cache.entries.insert(id, Entry { revision, asked: epoch, pending: true, drawn: None, used: clock });
            (true, None)
        }
    };
    drop(cache);
    // SAFETY: as above.
    if ask && let Some(question) = unsafe { question(msg, id, name.to_owned(), time.to_owned(), color, author) } {
        if let Some(ids) = ids
            && question.author.as_ref().is_none_or(|author| author.member.is_none())
        {
            await_member(id, ids);
        }
        enqueue(Job { question, revision, epoch });
    }
    drawn
}

// ---------------------------------------------------------------------------
// Drawing

/// Phoenix's own values in the props, put back when dropped.
struct Swap {
    props: usize,
    saved: Vec<(usize, [u8; 24])>,
    /// Keeps the time and colour Phoenix copies from alive for the call.
    _drawn: Arc<Drawn>,
    _time: Option<Vec<u8>>,
    _hsla: Option<Box<[f32; 4]>>,
}

impl Swap {
    fn put(&mut self, offset: usize, words: [usize; 3], len: usize) {
        let at = (self.props + offset) as *mut u8;
        // SAFETY: the props were read from this thread's closure call and
        // hold `len` words at `offset` (checked against their layout).
        unsafe {
            let mut saved = [0u8; 24];
            std::ptr::copy_nonoverlapping(at, saved.as_mut_ptr(), len * 8);
            self.saved.push((offset, saved));
            std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), at, len * 8);
        }
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        for (offset, saved) in self.saved.iter().rev() {
            let at = (self.props + offset) as *mut u8;
            let len = if *offset == LAYOUT.get().map_or(0, |layout| layout.name) { 16 } else { 24 };
            // SAFETY: puts back exactly what `put` took.
            unsafe { std::ptr::copy_nonoverlapping(saved.as_ptr(), at, len) };
        }
    }
}

/// Gives the author line about to be built from `env` the values its
/// decorators answered. Returns the guard that puts Phoenix's back.
///
/// # Safety
/// `env` is the closure's own argument, on Phoenix's UI thread.
unsafe fn prepare(env: usize) -> Option<Swap> {
    let layout = LAYOUT.get()?;
    // The closure draws nothing once its gate is taken.
    let gate = memory::read_usize(env)?;
    if memory::read(gate, 1)?.first() != Some(&1) {
        return None;
    }
    let props = memory::read_usize(env + layout.env_props)?;
    let span = layout.name.max(layout.time).max(layout.colors).max(OFF_PROPS_MESSAGE) + 24;
    let bytes = memory::read(props, span)?;
    let id = word(&bytes, OFF_PROPS_MESSAGE)? as u64;
    let name = read_text(word(&bytes, layout.name)?.wrapping_add(16), word(&bytes, layout.name + 8)?, 1024)?;
    let time = read_text(word(&bytes, layout.time + 8)?, word(&bytes, layout.time + 16)?, 1024)?;
    let msg = row_message(id);
    let color = name_colour(&bytes, layout.colors);
    let drawn = observe(id, msg, &name, &time, color)?;
    let mut swap = Swap { props, saved: Vec::new(), _drawn: Arc::clone(&drawn), _time: None, _hsla: None };
    if let Some((arc, len)) = drawn.name {
        swap.put(layout.name, [arc, len, 0], 2);
    }
    if let Some(text) = &drawn.decoration.time {
        let bytes = text.as_bytes().to_vec();
        swap.put(layout.time, [bytes.len(), bytes.as_ptr() as usize, bytes.len()], 3);
        swap._time = Some(bytes);
    }
    // Without colours of its own the name is drawn by a callback that reads
    // it from the user, not the props: a changed name is given the colour
    // Phoenix draws names in.
    let uncoloured = word(&bytes, layout.colors)? == usize::MAX;
    let colour = drawn.hsla.or_else(|| {
        (drawn.name.is_some() && uncoloured).then(|| crate::settings::colour(NAME_TOKEN).map(|rgba| hsla(rgba >> 8))).flatten()
    });
    if let Some(parts) = colour {
        let boxed = Box::new(parts);
        swap.put(layout.colors, [1, (&raw const *boxed) as usize, 1], 3);
        swap._hsla = Some(boxed);
    }
    Some(swap)
}

type ClosureFn = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;

unsafe extern "C" fn closure_detour(out: usize, env: usize, c: usize, d: usize) -> usize {
    // SAFETY: set before the hook could run.
    let original: ClosureFn = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let swap = if ACTIVE.load(Ordering::Acquire) {
        std::panic::catch_unwind(|| unsafe { prepare(env) }).ok().flatten()
    } else {
        None
    };
    // SAFETY: Phoenix's own arguments.
    let result = unsafe { original(out, env, c, d) };
    drop(swap);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn question() -> Question {
        let message = render::Snapshot::for_tests(1_300_000_000_000_000_000, 34, "hi");
        Question {
            message,
            guild: 0,
            name: "Some One".into(),
            time: "Today at 12:00".into(),
            pinned: true,
            nonce: Some(5),
            webhook: 0,
            color: None,
            author: None,
        }
    }

    fn decorator(answer: impl Fn(&serde_json::Value) -> Option<String> + Send + Sync + 'static) -> Arc<Decorator> {
        Arc::new(Box::new(move |_, _, _, json: &str| answer(&serde_json::from_str(json).unwrap())))
    }

    #[test]
    fn a_decorator_is_told_the_line() {
        let seen = decorator(|json| {
            assert_eq!(json["name"], "Some One");
            assert_eq!(json["time"], "Today at 12:00");
            assert_eq!(json["pinned"], true);
            assert_eq!(json["nonce"], "5");
            assert_eq!(json["utc_offset"], 60);
            assert_eq!(json["content"], "hi");
            assert_eq!((&json["owner"], &json["roles"], &json["permissions"]), (&false.into(), &Value::Null, &Value::Null));
            None
        });
        assert_eq!(combine(&question(), &[seen], 60), Decoration::default());
    }

    #[test]
    fn a_decorator_is_told_the_authors_roles() {
        let role = |id: u64, name: &str, color: u32, position: i32, permissions: u64| members::Role {
            id,
            name: name.into(),
            color,
            position,
            permissions,
            hoist: false,
            managed: id == 2,
            mentionable: false,
        };
        let mut asked = question();
        asked.author = Some(members::Author {
            owner: true,
            member: Some(members::Member {
                roles: vec![role(3, "Mods", 0x00ff00, 5, 1 << 13), role(2, "Bots", 0, 1, 0)],
                permissions: (1 << 13) | 1024,
            }),
        });
        let seen = decorator(|json| {
            assert_eq!(json["owner"], true);
            assert_eq!(json["permissions"], "9216");
            let roles = json["roles"].as_array().unwrap();
            assert_eq!(roles.len(), 2);
            assert_eq!((&roles[0]["id"], &roles[0]["name"], &roles[0]["color"]), (&"3".into(), &"Mods".into(), &"#00ff00".into()));
            assert_eq!((&roles[0]["position"], &roles[0]["permissions"]), (&5.into(), &"8192".into()));
            assert_eq!((&roles[1]["color"], &roles[1]["managed"]), (&Value::Null, &true.into()));
            None
        });
        combine(&asked, &[seen], 0);
    }

    #[test]
    fn decorators_run_in_turn_and_tags_go_before_the_time() {
        let first = decorator(|_| Some(r##"{"name":"Nick","color":"#ff0000","tags":["BOT"]}"##.into()));
        let second = decorator(|json| {
            assert_eq!(json["name"], "Nick");
            Some(r#"{"time":"12:00:01","tags":["  OWNER  "]}"#.into())
        });
        let decoration = combine(&question(), &[first, second], 0);
        assert_eq!(decoration.name.as_deref(), Some("Nick"));
        assert_eq!(decoration.color, Some(0xff0000));
        assert_eq!(decoration.time.as_deref(), Some("BOT · OWNER · 12:00:01"));
    }

    #[test]
    fn the_first_colour_stays_and_every_plugin_gets_a_tag() {
        let many = decorator(|_| Some(r##"{"color":"#ff0000","tags":["Owner","Admin","Mod","Staff","Bot"]}"##.into()));
        let one = decorator(|_| Some(r##"{"color":"#00ff00","tags":["he/him"]}"##.into()));
        let again = decorator(|_| Some(r#"{"tags":["OWNER"]}"#.into()));
        let decoration = combine(&question(), &[many, one, again], 0);
        assert_eq!(decoration.color, Some(0xff0000));
        assert!(decoration.time.unwrap().starts_with("Owner · he/him · Admin · Mod · "));
    }

    #[test]
    fn a_pass_or_a_malformed_answer_changes_nothing() {
        let pass = decorator(|_| None);
        let broken = decorator(|_| Some("{".into()));
        let same = decorator(|_| Some(r##"{"name":"Some One","color":"red","tags":["", "\n"]}"##.into()));
        assert_eq!(combine(&question(), &[pass, broken, same], 0), Decoration::default());
    }

    #[test]
    fn colours_become_hsla() {
        assert_eq!(hsla(0xffffff), [0.0, 0.0, 1.0, 1.0]);
        let red = hsla(0xff0000);
        assert_eq!((red[0], red[1], red[2]), (0.0, 1.0, 0.5));
        let blue = hsla(0x0000ff);
        assert!((blue[0] - 2.0 / 3.0).abs() < 1e-6);
        for colour in [0xff0000, 0x00ff00, 0x0000ff, 0x123456, 0xffffff, 0, 0x7f3fbf] {
            assert_eq!(rgb(hsla(colour)), colour);
        }
    }

    #[test]
    fn names_are_made_once() {
        let (arc, len) = intern_name("Nick");
        assert_eq!(intern_name("Nick"), (arc, len));
        // SAFETY: the interned block lives forever.
        let bytes = unsafe { std::slice::from_raw_parts((arc + 16) as *const u8, len) };
        assert_eq!(bytes, b"Nick");
    }

    #[test]
    fn lines_are_cut() {
        assert_eq!(line("a\nb", 10).as_deref(), Some("a b"));
        assert_eq!(line("ééé", 3).as_deref(), Some("é"));
        assert_eq!(line("  ", 3), None);
    }

    #[test]
    fn finds_the_author_line_in_every_build() {
        let mut paths: Vec<std::path::PathBuf> = protoncord_hook::builds::all()
            .into_iter()
            .filter(|(target, _)| target == "win-x64")
            .map(|(_, path)| path)
            .collect();
        paths.extend(protoncord_hook::location::installed());
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let site = find_closure(&image);
            let layout = site.as_ref().ok().map(|&site| closure_layout(&image, site));
            eprintln!("{}: {:x?} {layout:x?}", path.display(), site.as_ref().map(|site| site - image.base()));
            assert!(matches!(layout, Some(Ok(_))), "{}", path.display());
        }
    }
}
