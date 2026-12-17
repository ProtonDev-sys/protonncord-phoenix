//! `protoncord.lists`: plugins show a server's channels under other names.
//!
//! Phoenix builds a server's channel list (the `GuildSidebarLayout`
//! selector) on its worker threads whenever something in it changes: a
//! message, a voice state, the channel opened. Each row is a
//! `libdiscord_channels::SidebarRow` of 0xd8 bytes, made from the channel in
//! the client state by one constructor, `fn(out, state, ..) -> out`, with
//! seven arguments. The row's name is an `Arc<str>` at +0x80 (pointer) and
//! +0x88 (length), its channel's ID is at +0x90 and Discord's channel type
//! is a `u16` at +0xb4. `out` holds 2 at +0 when the channel has no row.
//!
//! The row is the constructor's alone until it returns, so a renamed row
//! gets its other name there, before Phoenix puts it in the list. The name
//! is an `Arc<str>` of the host's that is never freed, one per text. The
//! row's reference to Phoenix's own name is kept by the host, one per name,
//! so a name is never freed by the host either. The list is built again
//! from the channels, so with no namer the next build shows Phoenix's names.
//!
//! Namers are asked on a thread of the host's. A row whose name was not yet
//! asked about waits for the answer a short while; when a namer is slow the
//! rows are built as they are and the answer shows from the next build.
//!
//! Anchors, the same in 0.1.0.2208 and 0.1.0.2498: the function that makes
//! a row again from an old one copies the type and the flags after it with
//! `mov word [rsi+0xb4], r8w; movups [rsi+0xb6], xmm5`, and calls the
//! constructor: the only one of its callees that reads a channel's type
//! (`movzx ecx, word [rax+0xbc]; cmp cx, 0x14`) and writes the row's
//! (`mov word [rsi+0xb4], cx`). 2.0.101652 uses other registers and
//! compares the type with `cmp eax, 0x13; ja` before the same mask of
//! types without a row, `0x83c04`, so the constructor is also known by
//! those instructions in any register.

use crate::{code, log, sites::Site, tweaks::Tweak, window};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Channel list",
    sites: &["channel_list_row"],
    find,
    check,
    install,
};

/// The row copier writing the type and the flags after it.
const COPY: Pattern = Pattern::new("66 44 89 86 B4 00 00 00 0F 11 AE B6 00 00 00");
/// `movzx ecx, word [rax+0xbc]; cmp cx, 0x14`: the constructor reading the
/// channel's type.
const READS_TYPE: Pattern = Pattern::new("0F B7 88 BC 00 00 00 66 83 F9 14");
/// `mov word [rsi+0xb4], cx`: the constructor writing the row's type.
const WRITES_TYPE: Pattern = Pattern::new("66 89 8E B4 00 00 00");
/// Where a channel keeps its type, and the mask of the types that have no
/// row, which the constructor tests the type against.
const CHANNEL_TYPE: u64 = 0xbc;
const NO_ROW_TYPES: u32 = 0x83c04;
/// The constructor's arguments on the stack, which the hook passes on.
const STACK_ARGUMENTS: usize = 3;

const ROW_NAME: usize = 0x80;
const ROW_NAME_LEN: usize = 0x88;
const ROW_CHANNEL: usize = 0x90;
const ROW_TYPE: usize = 0xb4;
/// A name longer than this is left as it is.
const LONGEST_NAME: usize = 1024;
/// How long a row waits for a namer's first answer.
const WAIT: Duration = Duration::from_millis(150);
/// Answers kept; all are dropped when there are more.
const MAX_ANSWERS: usize = 16384;
/// Names of the host's; no more are made past this many.
const MAX_NAMES: usize = 65536;

/// Given `(channel, json)`, a plugin's name for the channel, if it has one.
pub(crate) type Namer = Box<dyn Fn(u64, &str) -> Option<String> + Send + Sync>;

struct Registered {
    owner: u64,
    namer: Arc<Namer>,
}

#[derive(Clone, Copy)]
enum Answer {
    /// Asked, not yet answered.
    Asked,
    Keep,
    /// The host's name: its `ArcInner` and length.
    Show(usize, usize),
}

struct Job {
    channel: u64,
    kind: u16,
    name: String,
    epoch: u64,
}

static NAMERS: RwLock<Vec<Registered>> = RwLock::new(Vec::new());
/// Some namer is set: the row hook looks at rows.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Raised whenever what a namer answers may have changed; an answer to an
/// older question is dropped.
static EPOCH: AtomicU64 = AtomicU64::new(1);
static ANSWERS: Mutex<Option<HashMap<(u64, String), Answer>>> = Mutex::new(None);
static ANSWERED: Condvar = Condvar::new();
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static JOB_READY: Condvar = Condvar::new();
static WORKER: OnceLock<bool> = OnceLock::new();
/// A wait ran out: rows do not wait again until the namers catch up.
static BEHIND: AtomicBool = AtomicBool::new(false);
/// The host's names by text.
static NAMES: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
/// Phoenix's names the host holds a reference to.
static HELD: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
static RENAMED: AtomicUsize = AtomicUsize::new(0);
static CONSTRUCTOR: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn set_namer(owner: u64, namer: Option<Namer>) {
    let mut namers = NAMERS.write().unwrap_or_else(PoisonError::into_inner);
    let had = namers.iter().any(|entry| entry.owner == owner);
    namers.retain(|entry| entry.owner != owner);
    let set = namer.is_some();
    if let Some(namer) = namer {
        namers.push(Registered { owner, namer: Arc::new(namer) });
    }
    let active = !namers.is_empty();
    ACTIVE.store(active, Ordering::Release);
    drop(namers);
    if had || set {
        forget_all();
    }
    if had && !active {
        log("lists", "INFO", "no plugin names channels any more: the list shows Phoenix's names from its next build");
    }
    if set {
        log("lists", "INFO", "a plugin names channels in the channel list");
        if let Err(why) = crate::tweaks::status(TWEAK.title) {
            log("lists", "WARN", &format!("the channel list cannot be changed in this Phoenix build: {why}"));
        }
    }
}

pub(crate) fn revoke(owner: u64) {
    let had = NAMERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|entry| entry.owner == owner);
    if had {
        set_namer(owner, None);
    }
}

/// `owner`'s answers changed: every channel is asked about again.
pub(crate) fn refresh(owner: u64) {
    let set = NAMERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|entry| entry.owner == owner);
    if set {
        forget_all();
    }
}

fn forget_all() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
    if let Some(answers) = ANSWERS.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        answers.clear();
    }
    JOBS.lock().unwrap_or_else(PoisonError::into_inner).clear();
    BEHIND.store(false, Ordering::Release);
    ANSWERED.notify_all();
    window::refresh();
}

/// Runs `name` through every namer in the order they were set, each given
/// the name the one before it left. `None` when none changed it.
fn ask(channel: u64, kind: u16, name: &str) -> Option<String> {
    let namers: Vec<Arc<Namer>> = NAMERS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|entry| Arc::clone(&entry.namer))
        .collect();
    let mut shown = name.to_owned();
    for namer in namers {
        let json = serde_json::json!({"id": channel.to_string(), "type": kind, "name": shown}).to_string();
        if let Some(answer) = namer(channel, &json).filter(|answer| valid(answer)) {
            shown = answer;
        }
    }
    (shown != name).then_some(shown)
}

/// Whether a namer's answer can be shown: one line, not empty, not too long.
fn valid(answer: &str) -> bool {
    !answer.trim().is_empty()
        && answer.len() <= protoncord_phoenix_api::MAX_CHANNEL_NAME
        && !answer.chars().any(char::is_control)
}

fn start_worker() -> bool {
    *WORKER.get_or_init(|| {
        thread::Builder::new()
            .name("protoncord-lists".into())
            .spawn(|| loop {
                let job = {
                    let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
                    loop {
                        if let Some(job) = jobs.pop_front() {
                            break job;
                        }
                        BEHIND.store(false, Ordering::Release);
                        jobs = JOB_READY.wait(jobs).unwrap_or_else(PoisonError::into_inner);
                    }
                };
                let answer = match ask(job.channel, job.kind, &job.name).and_then(|shown| name_of(&shown).map(|at| (at, shown.len()))) {
                    Some((at, len)) => Answer::Show(at, len),
                    None => Answer::Keep,
                };
                if EPOCH.load(Ordering::Acquire) == job.epoch {
                    let mut answers = ANSWERS.lock().unwrap_or_else(PoisonError::into_inner);
                    answers.get_or_insert_with(HashMap::new).insert((job.channel, job.name), answer);
                    drop(answers);
                    ANSWERED.notify_all();
                }
            })
            .is_ok()
    })
}

/// The host's `Arc<str>` holding `text`: made once, never freed.
fn name_of(text: &str) -> Option<usize> {
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let names = names.get_or_insert_with(HashMap::new);
    if let Some(&at) = names.get(text) {
        return Some(at);
    }
    if names.len() >= MAX_NAMES {
        return None;
    }
    // Whole words, so the counts are aligned as Arc's are.
    let mut words = vec![0u64; 2 + text.len().div_ceil(8)];
    // A strong count Phoenix's clones and drops can never bring to zero.
    words[0] = 1 << 40;
    words[1] = 1;
    let at = Box::leak(words.into_boxed_slice()).as_mut_ptr() as usize;
    // SAFETY: the allocation has room for the text after the two counts.
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), (at + 16) as *mut u8, text.len()) };
    names.insert(text.to_owned(), at);
    Some(at)
}

/// The name to show for a row, waiting a short while for a first answer.
fn answer_for(channel: u64, kind: u16, name: &str) -> Option<(usize, usize)> {
    let key = (channel, name.to_owned());
    let mut answers = ANSWERS.lock().unwrap_or_else(PoisonError::into_inner);
    let map = answers.get_or_insert_with(HashMap::new);
    match map.get(&key) {
        Some(Answer::Show(at, len)) => return Some((*at, *len)),
        Some(Answer::Keep) => return None,
        Some(Answer::Asked) => {}
        None => {
            if map.len() >= MAX_ANSWERS {
                map.clear();
            }
            if !start_worker() {
                return None;
            }
            map.insert(key.clone(), Answer::Asked);
            let epoch = EPOCH.load(Ordering::Acquire);
            JOBS.lock().unwrap_or_else(PoisonError::into_inner).push_back(Job { channel, kind, name: key.1.clone(), epoch });
            JOB_READY.notify_one();
        }
    }
    if BEHIND.load(Ordering::Acquire) {
        return None;
    }
    let deadline = Instant::now() + WAIT;
    loop {
        match answers.as_ref().and_then(|map| map.get(&key)) {
            Some(Answer::Show(at, len)) => return Some((*at, *len)),
            Some(Answer::Asked) => {}
            _ => return None,
        }
        let now = Instant::now();
        if now >= deadline {
            BEHIND.store(true, Ordering::Release);
            return None;
        }
        answers = ANSWERED.wait_timeout(answers, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// The row at `out` was just made: shows it under a namer's name.
extern "system" fn row_made(out: usize) {
    if !ACTIVE.load(Ordering::Acquire) || out == 0 {
        return;
    }
    // SAFETY: `out` is the row the constructor just wrote and returned; it
    // is not in the list yet, so nothing else reads or writes it.
    unsafe {
        if *(out as *const u64) >= 2 {
            return;
        }
        let name = *((out + ROW_NAME) as *const usize);
        let len = *((out + ROW_NAME_LEN) as *const usize);
        if name == 0 || len > LONGEST_NAME {
            return;
        }
        let bytes = std::slice::from_raw_parts((name + 16) as *const u8, len);
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        let channel = *((out + ROW_CHANNEL) as *const u64);
        let kind = *((out + ROW_TYPE) as *const u16);
        let Some((shown, shown_len)) = answer_for(channel, kind, text) else { return };
        if shown == name {
            return;
        }
        // The row's reference to Phoenix's name: the host keeps the first
        // it takes of each name and lets go of the rest. Kept, the count
        // stays above one, so letting go never frees the name.
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if !held.get_or_insert_with(HashSet::new).insert(name) {
            (*(name as *const AtomicUsize)).fetch_sub(1, Ordering::AcqRel);
        }
        drop(held);
        *((out + ROW_NAME) as *mut usize) = shown;
        *((out + ROW_NAME_LEN) as *mut usize) = shown_len;
    }
    let count = RENAMED.fetch_add(1, Ordering::AcqRel) + 1;
    if count == 1 || count % 500 == 0 {
        log("lists", "INFO", &format!("showed a channel under a plugin's name ({count} so far)"));
    }
}

/// Calls the constructor with its arguments, then [`row_made`] with the
/// row it returns.
#[unsafe(naked)]
unsafe extern "C" fn constructor_hook() {
    std::arch::naked_asm!(
        "sub rsp, 0x58",
        "mov [rsp + 0x40], rcx",
        // The three stack arguments, from above the return address.
        "mov rax, [rsp + 0x80]",
        "mov [rsp + 0x20], rax",
        "mov rax, [rsp + 0x88]",
        "mov [rsp + 0x28], rax",
        "mov rax, [rsp + 0x90]",
        "mov [rsp + 0x30], rax",
        "call qword ptr [rip + {original}]",
        "mov [rsp + 0x48], rax",
        "mov rcx, [rsp + 0x40]",
        "call {made}",
        "mov rax, [rsp + 0x48]",
        "add rsp, 0x58",
        "ret",
        original = sym CONSTRUCTOR,
        made = sym row_made,
    )
}

fn find(image: &Image) -> Vec<Site> {
    vec![constructor(image)]
}

fn constructor(image: &Image) -> Site {
    let copiers: Vec<usize> = image.scan(COPY).into_iter().filter_map(|at| image.function(at).map(|(start, _)| start)).collect();
    let [copier] = copiers[..] else {
        return Err(format!("found {} row copiers, not 1", copiers.len()));
    };
    let mut targets = code::call_targets(image, copier).ok_or("the row copier is unreadable")?;
    targets.sort_unstable();
    targets.dedup();
    let constructors: Vec<usize> = targets.into_iter().filter(|&target| is_constructor(image, target)).collect();
    match constructors[..] {
        [constructor] => Ok(constructor),
        _ => Err(format!("the row copier calls {} row constructors, not 1", constructors.len())),
    }
}

fn is_constructor(image: &Image, function: usize) -> bool {
    let Some(code) = image.function_code(function) else { return false };
    if READS_TYPE.find_in(code).len() == 1 && WRITES_TYPE.find_in(code).len() == 1 {
        return true;
    }
    let Some(body) = code::function(image, function) else { return false };
    reads_type(&body) == 1 && writes_type(&body) == 1
}

/// How many times `body` reads a channel's type as the constructor does
/// (2.0.101652, in any register): `movzx r32, word [r + 0xbc]`, then
/// `cmp r, 0x14` or `cmp r, 0x13; ja` and the mask `0x83c04` of the types
/// that have no row.
fn reads_type(body: &[Instruction]) -> usize {
    body.iter()
        .enumerate()
        .filter(|(index, read)| {
            read.code() == Code::Movzx_r32_rm16
                && read.memory_index() == Register::None
                && read.memory_displacement64() == CHANNEL_TYPE
                && !read.is_ip_rel_memory_operand()
                && body[index + 1..(index + 6).min(body.len())].iter().any(|next| {
                    next.mnemonic() == Mnemonic::Mov
                        && next.op1_kind() == OpKind::Immediate32
                        && next.immediate32() == NO_ROW_TYPES
                })
                && body[index + 1..(index + 3).min(body.len())].iter().any(|next| {
                    next.mnemonic() == Mnemonic::Cmp
                        && next.op0_kind() == OpKind::Register
                        && next.op0_register().full_register() == read.op0_register().full_register()
                        && matches!(next.try_immediate(1), Ok(0x13 | 0x14))
                })
        })
        .count()
}

/// How many times `body` writes the row's type, `mov word [r + 0xb4], r16`.
fn writes_type(body: &[Instruction]) -> usize {
    body.iter()
        .filter(|write| {
            write.code() == Code::Mov_rm16_r16
                && write.op0_kind() == OpKind::Memory
                && write.memory_index() == Register::None
                && write.memory_displacement64() == ROW_TYPE as u64
                && !matches!(write.memory_base(), Register::RSP | Register::RBP | Register::RIP)
        })
        .count()
}

/// How many stack arguments the function at `function` reads: from its
/// frame setup (`push`es, `sub rsp, n`, `lea rbp, [rsp + m]`) and the
/// highest `[rbp + d]` it reads above its return address.
fn stack_arguments(image: &Image, function: usize) -> Option<usize> {
    let body = code::function(image, function)?;
    let mut pushes = 0;
    let mut frame = None;
    let mut rbp = None;
    for instruction in body.iter().take(16) {
        match instruction.mnemonic() {
            Mnemonic::Push if instruction.op0_kind() == OpKind::Register => pushes += 1,
            Mnemonic::Sub if instruction.op0_register() == Register::RSP => frame = Some(instruction.immediate(1) as usize),
            Mnemonic::Lea if instruction.op0_register() == Register::RBP && instruction.memory_base() == Register::RSP => {
                rbp = Some(instruction.memory_displacement64() as usize);
                break;
            }
            _ => {}
        }
    }
    let (frame, rbp) = (frame?, rbp?);
    // The first stack argument, past the return address and the home slots.
    let first = (frame + pushes * 8 + 8 + 0x20).checked_sub(rbp)?;
    let highest = body
        .iter()
        .filter(|instruction| instruction.memory_base() == Register::RBP && instruction.memory_index() == Register::None)
        .map(|instruction| instruction.memory_displacement64() as i64)
        .filter(|&displacement| displacement >= first as i64 && displacement < first as i64 + 0x100)
        .max();
    Some(highest.map_or(0, |highest| (highest as usize - first) / 8 + 1))
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let site = sites[0];
    if image.function(site).map(|(start, _)| start) != Some(site) || !is_constructor(image, site) {
        return Err("the row constructor changed".into());
    }
    match stack_arguments(image, site) {
        Some(count) if count <= STACK_ARGUMENTS => Ok(()),
        Some(count) => Err(format!("the row constructor takes {count} stack arguments, not {STACK_ARGUMENTS}")),
        None => Err("the row constructor's frame is not as expected".into()),
    }
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the constructor; the hook
    // passes every register and stack argument on and returns its result.
    let original = unsafe { protoncord_hook::hook(image, sites[0], constructor_hook as *const () as usize)? };
    CONSTRUCTOR.store(original, Ordering::Release);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_must_be_one_short_line() {
        assert!(valid("general-chat"));
        assert!(!valid(""));
        assert!(!valid("   "));
        assert!(!valid("two\nlines"));
        assert!(!valid(&"x".repeat(protoncord_phoenix_api::MAX_CHANNEL_NAME + 1)));
    }

    #[test]
    fn names_are_made_once_and_aligned() {
        let first = name_of("product-updates").unwrap();
        assert_eq!(first % 8, 0);
        assert_eq!(name_of("product-updates"), Some(first));
        // SAFETY: the name was just made with this text.
        let text = unsafe { std::slice::from_raw_parts((first + 16) as *const u8, 15) };
        assert_eq!(text, b"product-updates");
        assert_ne!(name_of("discord-updates"), Some(first));
    }

    #[test]
    fn finds_the_row_constructor_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            protoncord_hook::location::installed()
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let site = constructor(&image).unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &[site]).unwrap_or_else(|error| panic!("{target}: {error}"));
            assert_eq!(stack_arguments(&image, site), Some(STACK_ARGUMENTS), "{target}");
            eprintln!("{target}: row constructor {:x}", site - image.base());
        }
    }
}
