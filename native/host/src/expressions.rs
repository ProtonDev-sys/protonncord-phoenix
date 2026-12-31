//! `protoncord.expressions`: how Phoenix offers emojis, stickers and GIFs,
//! changed by rules plugins give. Version 1 has two places: the emoji
//! autocomplete in the message box (typing `:smi`), here, and what picking
//! a GIF or a sticker does (`picks.rs`).
//!
//! Phoenix searches emojis for the autocomplete in one function of
//! `markup/src\emoji\search.rs`'s caller chain: of the functions that load
//! a panic location in that file, one is called by a single function, and
//! of that one's callers the search is the one that calls it twice (once
//! for unicode emojis, once for server emojis). Nothing in 2.0.102306 names
//! that file; there the search is the function that names its own file,
//! `expressions/src\autocomplete.rs`, and sorts and cuts its matches as
//! below. It fills a `Vec` of results
//! (`fn(out, ...) -> out`), each a fixed-size record whose size the search
//! passes to its final collect (`push 8; pop rdx; mov r8d, size`, or since
//! 2.0.101652 `mov qword [rsp + 0x20], size; mov r9d, 8`).
//!
//! Before mapping its matches to results the search sorts them and cuts
//! them to the number the list shows, through a small function
//! (`fn(&mut Vec<Match>, limit)`, sort then `truncate`). While a rule
//! removes results, the host lets that cut keep more, removes results from
//! the full list and cuts it to the old number itself, so the list is as
//! long as before.
//!
//! A removed result is dropped with Phoenix's own `drop_in_place` for the
//! record, found where Phoenix consumes the results: a caller further up
//! the search's chain collects them in place (`imul r8, [len], size`, then
//! a call), and that collect's leftover-drop loop steps by the record size
//! around a call to it (`lea rdi, [rsi + size]` before the call, or since
//! 2.0.101652 `add rbx, size` after it).
//!
//! A record starts with its kind (0 unicode, 1 a server's), the name as a
//! `String` at 0x10, and the text the message gets as a `String` at 0x28:
//! the emoji itself, or `<:name:id>` (`<a:name:id>` when animated) for a
//! server's. Records that do not read that way are left as they are.

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use protoncord_phoenix_api::{INVALID_ARGUMENT, Status};
use serde::Deserialize;
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Where Phoenix's emoji search lives.
pub(crate) const SOURCE: &[u8] = b"markup/src\\emoji\\search.rs";
/// Where the autocomplete that searches through it lives.
pub(crate) const AUTOCOMPLETE_SOURCE: &[u8] = b"expressions/src\\autocomplete.rs";
/// How much longer than the list the search's cut may run while results
/// are removed.
const LIMIT_FACTOR: usize = 8;
/// The most results the host reads in one search.
const MOST_RESULTS: usize = 100_000;

pub(crate) const EMOJI_AUTOCOMPLETE_TWEAK: Tweak = Tweak {
    title: "Emoji autocomplete",
    sites: &["emoji_autocomplete", "emoji_autocomplete_limit", "emoji_result_drop"],
    find,
    check,
    install,
};

/// Whether server emojis are left out of the autocomplete: 1 while any
/// plugin's rules say so.
static NO_SERVERS: AtomicU8 = AtomicU8::new(0);
/// Whether the account's favourite emojis lead the autocomplete: 1 while
/// any plugin's rules say so.
static FAVORITES_FIRST: AtomicU8 = AtomicU8::new(0);
static SEARCH: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(0);
static DROP: AtomicUsize = AtomicUsize::new(0);
/// The size of one result record.
static STRIDE: AtomicUsize = AtomicUsize::new(0);
/// When the host last logged what it removed, in seconds.
static LOGGED: AtomicU64 = AtomicU64::new(0);
/// Whether the host has said it could not read a result.
static UNREADABLE: AtomicU8 = AtomicU8::new(0);
/// Each plugin generation's rules.
static RULES: Mutex<BTreeMap<u64, Rules>> = Mutex::new(BTreeMap::new());

thread_local! {
    /// Inside a search the host changes: the list's own length, once the
    /// cut has run (`usize::MAX` for no cut).
    static CUT: Cell<Option<Option<usize>>> = const { Cell::new(None) };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rules {
    /// No server emojis in the autocomplete.
    no_server_emojis: bool,
    /// The account's favourite emojis first in the autocomplete.
    favorites_first: bool,
    /// A picked GIF goes into the message box instead of being sent.
    gif_insert: bool,
    /// So does a picked sticker's link.
    sticker_insert: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesText {
    #[serde(default)]
    emoji_autocomplete: Option<EmojiAutocompleteText>,
    #[serde(default)]
    gif_picker: Option<PickerText>,
    #[serde(default)]
    sticker_picker: Option<PickerText>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PickerText {
    #[serde(default)]
    pick: Pick,
}

/// What picking does.
#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Pick {
    /// Phoenix's own way: the pick is sent.
    #[default]
    Send,
    /// The pick goes into the message box.
    Insert,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmojiAutocompleteText {
    #[serde(default)]
    servers: Servers,
    #[serde(default)]
    favorites: Favorites,
}

/// Where the account's favourite emojis go in the autocomplete.
#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Favorites {
    /// Phoenix's own order.
    #[default]
    Mixed,
    /// Ahead of the rest.
    First,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Servers {
    #[default]
    All,
    None,
}

/// Reads a plugin's rules; `None` for none.
fn parse(text: &str) -> Result<Option<Rules>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    if !text.trim_start().starts_with('{') {
        return Err("rules are a JSON object".into());
    }
    let rules: RulesText = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let no_server_emojis = rules.emoji_autocomplete.as_ref().is_some_and(|emoji| emoji.servers == Servers::None);
    let favorites_first = rules.emoji_autocomplete.as_ref().is_some_and(|emoji| emoji.favorites == Favorites::First);
    let gif_insert = rules.gif_picker.is_some_and(|picker| picker.pick == Pick::Insert);
    let sticker_insert = rules.sticker_picker.is_some_and(|picker| picker.pick == Pick::Insert);
    Ok(Some(Rules { no_server_emojis, favorites_first, gif_insert, sticker_insert }))
}

/// Whether this Phoenix build has each place, by feature name.
pub(crate) fn features() -> Vec<(&'static str, Result<(), String>)> {
    vec![
        ("expressions.emoji_autocomplete", crate::tweaks::status(EMOJI_AUTOCOMPLETE_TWEAK.title)),
        ("expressions.react", crate::reactions::available()),
        ("expressions.gif_pick", crate::picks::gif_available()),
        ("expressions.sticker_pick", crate::picks::sticker_available()),
    ]
}

/// Replaces `owner`'s rules with `text`; empty removes them. A rule this
/// build has no place for is kept all the same, and only its hook would read
/// it: the answer is what the rules need that is missing, and why.
pub(crate) fn set(owner: u64, text: &str) -> Result<Vec<(&'static str, String)>, Status> {
    let rules = match parse(text) {
        Ok(rules) => rules,
        Err(why) => {
            crate::log("expressions", "WARN", &format!("rules a plugin gave cannot be read: {why}"));
            return Err(INVALID_ARGUMENT);
        }
    };
    let mut missing = Vec::new();
    if let Some(rules) = rules {
        for (wanted, feature, status) in [
            (
                rules.no_server_emojis || rules.favorites_first,
                "emoji autocomplete",
                crate::tweaks::status(EMOJI_AUTOCOMPLETE_TWEAK.title),
            ),
            (rules.gif_insert, "GIF picks", crate::picks::gif_available()),
            (rules.sticker_insert, "sticker picks", crate::picks::sticker_available()),
        ] {
            if let (true, Err(why)) = (wanted, status) {
                missing.push((feature, why));
            }
        }
    }
    change(|all| match rules {
        Some(rules) => {
            all.insert(owner, rules);
        }
        None => {
            all.remove(&owner);
        }
    });
    Ok(missing)
}

/// Removes every rule `owner` gave.
pub(crate) fn revoke(owner: u64) {
    change(|all| {
        all.remove(&owner);
    });
}

fn change(edit: impl FnOnce(&mut BTreeMap<u64, Rules>)) {
    let mut all = RULES.lock().unwrap_or_else(PoisonError::into_inner);
    edit(&mut all);
    let now = u8::from(all.values().any(|rules| rules.no_server_emojis));
    if NO_SERVERS.swap(now, Ordering::AcqRel) != now {
        let what = if now == 1 { "leaves server emojis out, as a plugin asked" } else { "shows server emojis again" };
        crate::log("expressions", "INFO", &format!("emoji autocomplete {what}"));
    }
    let first = u8::from(all.values().any(|rules| rules.favorites_first));
    if FAVORITES_FIRST.swap(first, Ordering::AcqRel) != first {
        let what = if first == 1 { "puts favourite emojis first, as a plugin asked" } else { "keeps Phoenix's own order again" };
        crate::log("expressions", "INFO", &format!("emoji autocomplete {what}"));
        // Only the autocomplete hook puts them first.
        if first == 1 && crate::tweaks::status(EMOJI_AUTOCOMPLETE_TWEAK.title).is_ok() {
            crate::favorites::refresh();
        }
    }
    crate::picks::set_gif_insert(all.values().any(|rules| rules.gif_insert));
    crate::picks::set_sticker_insert(all.values().any(|rules| rules.sticker_insert));
}

fn starts_of(image: &Image, sites: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
    sites.into_iter().filter_map(|site| image.function(site)).map(|(start, _)| start).collect()
}

fn callers(image: &Image, targets: &BTreeSet<usize>) -> BTreeSet<usize> {
    let targets: Vec<usize> = targets.iter().copied().collect();
    starts_of(image, image.call_references(&targets).into_iter().map(|(_, site)| site))
}

/// The search, by what it calls, or by its own file where that one's is gone.
fn find_search(image: &Image) -> Result<usize, String> {
    let helpers = callers(image, &code::source_functions(image, SOURCE));
    if helpers.is_empty() { search_by_file(image) } else { search_by_helper(image, &helpers) }
}

/// The search as the one function that names the autocomplete's file and
/// calls the sort-then-cut and a collect of the results.
fn search_by_file(image: &Image) -> Result<usize, String> {
    let named = code::source_functions(image, AUTOCOMPLETE_SOURCE);
    let found: Vec<usize> =
        named.into_iter().filter(|&start| find_cut(image, start).is_ok() && find_stride(image, start).is_ok()).collect();
    match found[..] {
        [search] => Ok(search),
        _ => Err(format!("found {} emoji searches in the autocomplete, not 1", found.len())),
    }
}

/// The search as the caller of the search helper that calls it twice.
fn search_by_helper(image: &Image, helpers: &BTreeSet<usize>) -> Result<usize, String> {
    let targets: Vec<usize> = helpers.iter().copied().collect();
    let mut counts = BTreeMap::<usize, usize>::new();
    for (_, site) in image.call_references(&targets) {
        if let Some((start, _)) = image.function(site) {
            *counts.entry(start).or_default() += 1;
        }
    }
    let twice: Vec<usize> = counts.into_iter().filter(|&(_, count)| count == 2).map(|(start, _)| start).collect();
    match twice[..] {
        [search] => Ok(search),
        _ => Err(format!("found {} emoji searches, not 1", twice.len())),
    }
}

/// The fifth argument each call in `body` is given as an immediate
/// (`mov qword [rsp + 0x20], imm`), by the call's address.
fn fifth_immediates(body: &[iced_x86::Instruction]) -> BTreeMap<usize, u64> {
    let mut fifth = None;
    let mut found = BTreeMap::new();
    for instruction in body {
        if instruction.code() == Code::Mov_rm64_imm32
            && instruction.memory_base() == Register::RSP
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0x20
        {
            fifth = Some(instruction.immediate(1));
        } else if instruction.mnemonic() == Mnemonic::Call {
            if let Some(value) = fifth.take() {
                found.insert(instruction.ip() as usize, value);
            }
        }
    }
    found
}

/// The result record's size: what the search's final collect is given,
/// as `with_capacity_in(capacity, 8, size)` or, on newer builds,
/// `try_allocate_in(out, capacity, zeroed, 8, size)`.
fn find_stride(image: &Image, search: usize) -> Result<usize, String> {
    let targets: BTreeSet<usize> = code::call_targets(image, search).ok_or("the emoji search is unreadable")?.into_iter().collect();
    let mut strides = BTreeSet::new();
    for target in targets {
        let Some(head) = image.read(target, 0x60) else { continue };
        let body: Vec<_> = code::instructions(head, target).collect();
        let fifth = fifth_immediates(&body);
        for call in code::calls(&body) {
            let size = match call.args {
                [_, code::Value::Immediate(8), code::Value::Immediate(size), _] => size,
                [_, _, _, code::Value::Immediate(8)] => match fifth.get(&call.at) {
                    Some(&size) => size,
                    None => continue,
                },
                _ => continue,
            };
            if (0x80..=0x400).contains(&size) && size % 8 == 0 {
                strides.insert(size as usize);
            }
        }
    }
    match strides.into_iter().collect::<Vec<_>>()[..] {
        [stride] => Ok(stride),
        ref found => Err(format!("found {} result sizes in the emoji search, not 1", found.len())),
    }
}

/// Whether the function at `start` is the sort-then-cut: small, two calls,
/// a comparator loaded into `r9`, and a test of the limit.
fn is_cut(image: &Image, start: usize) -> bool {
    let Some((begin, end)) = image.function(start) else { return false };
    if begin != start || end - begin > 0x80 {
        return false;
    }
    let Some(body) = code::function(image, start) else { return false };
    let calls = body.iter().filter(|instruction| instruction.mnemonic() == Mnemonic::Call).count();
    let comparator = body.iter().any(|instruction| {
        instruction.code() == Code::Lea_r64_m && instruction.is_ip_rel_memory_operand() && instruction.op0_register() == Register::R9
    });
    let tests = body.iter().any(|instruction| instruction.mnemonic() == Mnemonic::Test);
    calls == 2 && comparator && tests
}

fn find_cut(image: &Image, search: usize) -> Result<usize, String> {
    let targets: BTreeSet<usize> = code::call_targets(image, search).ok_or("the emoji search is unreadable")?.into_iter().collect();
    let cuts: Vec<usize> = targets.into_iter().filter(|&target| is_cut(image, target)).collect();
    match cuts[..] {
        [cut] => Ok(cut),
        _ => Err(format!("found {} cuts in the emoji search, not 1", cuts.len())),
    }
}

/// Whether `instruction` is `lea reg, [reg + stride]`.
fn steps_by(instruction: &iced_x86::Instruction, stride: usize) -> bool {
    instruction.code() == Code::Lea_r64_m
        && !instruction.is_ip_rel_memory_operand()
        && instruction.memory_index() == Register::None
        && instruction.memory_displacement64() == stride as u64
}

/// Whether `instruction` is `add reg, stride`.
fn adds(instruction: &iced_x86::Instruction, stride: usize) -> bool {
    instruction.code() == Code::Add_rm64_imm32
        && instruction.op0_kind() == OpKind::Register
        && instruction.immediate(1) == stride as u64
}

/// Whether the function at `start` reads as the record's drop: it drops
/// the name first (`add rcx, 0x10`, call), then the text at 0x28 and the
/// server's name at 0x40 among the rest.
fn is_drop(image: &Image, start: usize) -> bool {
    if image.function(start).map(|(begin, _)| begin) != Some(start) {
        return false;
    }
    let Some(body) = code::function(image, start) else { return false };
    let name_first = body.iter().take(12).position(|instruction| {
        instruction.code() == Code::Add_rm64_imm8 && instruction.op0_register() == Register::RCX && instruction.immediate(1) == 0x10
    });
    let fields = |offset: u64| {
        body.iter().any(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.op0_register() == Register::RCX
                && instruction.memory_index() == Register::None
                && instruction.memory_displacement64() == offset
        })
    };
    name_first.is_some_and(|at| body.get(at + 1).is_some_and(|next| next.mnemonic() == Mnemonic::Call))
        && fields(0x28)
        && fields(0x40)
}

/// The record's drop, from where the results are consumed.
fn find_drop(image: &Image, search: usize, stride: usize) -> Result<usize, String> {
    let wrappers = callers(image, &BTreeSet::from([search]));
    let users = callers(image, &wrappers);
    let takers = callers(image, &users);
    let takers: Vec<usize> = takers.into_iter().collect();
    let mut drops = BTreeSet::new();
    for (_, site) in image.call_references(&takers) {
        let Some(after) = image.read(site + 5, 0x100) else { continue };
        let mut sized = false;
        let mut collect = None;
        for instruction in code::instructions(after, site + 5).take(40) {
            if instruction.mnemonic() == Mnemonic::Imul
                && instruction.op_count() == 3
                && matches!(instruction.op2_kind(), OpKind::Immediate32to64 | OpKind::Immediate8to64)
                && instruction.immediate(2) == stride as u64
            {
                sized = true;
            } else if sized && instruction.mnemonic() == Mnemonic::Call {
                if instruction.op0_kind() == OpKind::NearBranch64 {
                    collect = Some(instruction.near_branch64() as usize);
                }
                break;
            }
        }
        let Some(collect) = collect else { continue };
        let mut leftovers = BTreeSet::new();
        for callee in code::call_targets(image, collect).unwrap_or_default() {
            leftovers.insert(callee);
            for nested in code::call_targets(image, callee).unwrap_or_default() {
                leftovers.insert(nested);
            }
        }
        for leftover in leftovers {
            let Some(body) = code::function(image, leftover) else { continue };
            for (at, instruction) in body.iter().enumerate() {
                let call = if steps_by(instruction, stride) {
                    // The next record's address, then the drop of this one.
                    body[at..].iter().take(8).find(|next| next.mnemonic() == Mnemonic::Call)
                } else if adds(instruction, stride) {
                    // Since 2.0.101652: the drop, then the step.
                    body[at.saturating_sub(8)..at].iter().rev().find(|before| before.mnemonic() == Mnemonic::Call)
                } else {
                    continue;
                };
                if let Some(call) = call
                    && call.op0_kind() == OpKind::NearBranch64
                    && is_drop(image, call.near_branch64() as usize)
                {
                    drops.insert(call.near_branch64() as usize);
                }
            }
        }
    }
    // Phoenix may carry copies of the same drop; any of them does.
    drops.first().copied().ok_or_else(|| "found no drop for emoji results".into())
}

fn find(image: &Image) -> Vec<Site> {
    let search = match find_search(image) {
        Ok(search) => search,
        Err(why) => return vec![Err(why.clone()), Err(why.clone()), Err(why)],
    };
    let stride = find_stride(image, search);
    let drop = stride.clone().and_then(|stride| find_drop(image, search, stride));
    vec![Ok(search), find_cut(image, search), drop]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let [search, cut, drop] = sites[..] else { return Err("the emoji autocomplete has 3 sites".into()) };
    if image.function(search).map(|(start, _)| start) != Some(search)
        || !code::call_targets(image, search).is_some_and(|targets| targets.contains(&cut))
    {
        return Err("the emoji search changed".into());
    }
    if !is_cut(image, cut) {
        return Err("the emoji search's cut changed".into());
    }
    if !is_drop(image, drop) {
        return Err("the emoji result drop changed".into());
    }
    find_stride(image, search).map(|_| ())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    STRIDE.store(find_stride(image, sites[0])?, Ordering::Release);
    DROP.store(sites[2], Ordering::Release);
    // SAFETY: the caller guarantees no thread runs either function; each
    // detour has the function's signature and passes every argument on.
    unsafe {
        let original = protoncord_hook::hook(image, sites[1], protoncord_hook::detour!(cut_detour, 2))?;
        LIMIT.store(original, Ordering::Release);
        let original = protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(search_detour, 13))?;
        SEARCH.store(original, Ordering::Release);
    }
    Ok(())
}

/// The search takes the result `Vec` and up to nine more arguments on
/// the stack after the four in registers, all integers or pointers; the
/// detour passes on as many as the newest build takes, and the extra ones
/// are slots of the caller's frame the search does not read.
type Search = unsafe extern "C" fn(
    usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize,
) -> usize;
type Cut = unsafe extern "C" fn(usize, usize);

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn search_detour(
    out: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
    a7: usize,
    a8: usize,
    a9: usize,
    a10: usize,
    a11: usize,
    a12: usize,
    a13: usize,
) -> usize {
    // SAFETY: installed only once SEARCH holds the original.
    let original: Search = unsafe { std::mem::transmute(SEARCH.load(Ordering::Acquire)) };
    if NO_SERVERS.load(Ordering::Relaxed) == 0 && FAVORITES_FIRST.load(Ordering::Relaxed) == 0 {
        // SAFETY: Phoenix's own call.
        return unsafe { original(out, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13) };
    }
    CUT.with(|cut| cut.set(Some(None)));
    // SAFETY: Phoenix's own call.
    let returned = unsafe { original(out, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13) };
    let cut = CUT.with(|cut| cut.take()).flatten();
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the search filled `out` with its results.
        unsafe { leave_out(out, cut) }
    });
    returned
}

unsafe extern "C" fn cut_detour(matches: usize, limit: usize) {
    // SAFETY: installed only once LIMIT holds the original.
    let original: Cut = unsafe { std::mem::transmute(LIMIT.load(Ordering::Acquire)) };
    let limit = CUT.with(|cut| match cut.get() {
        Some(None) => {
            cut.set(Some(Some(if limit == 0 { usize::MAX } else { limit })));
            limit.saturating_mul(LIMIT_FACTOR)
        }
        _ => limit,
    });
    // SAFETY: Phoenix's own call, with a later cut.
    unsafe { original(matches, limit) }
}

/// A Rust `String`'s bytes at `at`, if it reads as one.
///
/// # Safety
/// `at` must point to a result record's field.
unsafe fn string_at(at: usize) -> Option<&'static [u8]> {
    // SAFETY: the caller's record is readable.
    let [capacity, pointer, length] = unsafe { std::ptr::read(at as *const [usize; 3]) };
    if pointer == 0 || length > capacity || length > 4096 {
        return None;
    }
    // SAFETY: a String's pointer and length describe its bytes.
    Some(unsafe { std::slice::from_raw_parts(pointer as *const u8, length) })
}

/// What the autocomplete shows of a result: whether it is a server's emoji,
/// and the ID, name and text a favourite may name it by.
struct Shown<'a> {
    server: bool,
    id: u64,
    name: &'a str,
    text: &'a str,
}

/// The result record at `at`, if it reads as one.
///
/// # Safety
/// `at` must point to a result record.
unsafe fn shown(at: usize) -> Option<Shown<'static>> {
    // SAFETY: the record is readable.
    let (kind, id) = unsafe { (std::ptr::read(at as *const u64), std::ptr::read((at + 8) as *const u64)) };
    // SAFETY: fields of the record.
    let (name, text) = unsafe { (string_at(at + 0x10)?, string_at(at + 0x28)?) };
    let name = std::str::from_utf8(name).ok()?;
    let text = std::str::from_utf8(text).ok()?;
    let server = (text.starts_with("<:") || text.starts_with("<a:")) && text.ends_with('>');
    match (kind, server) {
        (0, false) | (1, true) => Some(Shown { server, id, name, text }),
        _ => None,
    }
}

/// Whether the account has `shown` as a favourite: a server's emoji by its
/// ID, a standard one by its name or itself.
fn is_favorite(shown: &Shown<'_>, favorites: &[String]) -> bool {
    if shown.server {
        let id = shown.id.to_string();
        favorites.iter().any(|favorite| *favorite == id)
    } else {
        favorites.iter().any(|favorite| favorite == shown.name || favorite == shown.text)
    }
}

/// Removes server emojis from the results in the `Vec` at `out` when a
/// rule says so, puts favourites first when one says so, then cuts them
/// to `length`, the list's own length.
///
/// # Safety
/// `out` must be the search's filled result `Vec`.
unsafe fn leave_out(out: usize, length: Option<usize>) {
    let stride = STRIDE.load(Ordering::Acquire);
    let drop = DROP.load(Ordering::Acquire);
    if stride == 0 || drop == 0 {
        return;
    }
    // SAFETY: a Vec is its capacity, pointer and length.
    let [capacity, pointer, count] = unsafe { std::ptr::read(out as *const [usize; 3]) };
    if pointer == 0 || count > capacity || count > MOST_RESULTS {
        return;
    }
    let length = length.unwrap_or(usize::MAX);
    let no_servers = NO_SERVERS.load(Ordering::Relaxed) == 1;
    let favorites = if FAVORITES_FIRST.load(Ordering::Relaxed) == 1 {
        crate::favorites::refresh();
        crate::favorites::cached().map(|favorites| favorites.emojis).unwrap_or_default()
    } else {
        Vec::new()
    };
    // SAFETY: the records are the Vec's first `count` elements.
    let read: Option<Vec<(bool, bool)>> = (0..count)
        .map(|index| unsafe { shown(pointer + index * stride) })
        .map(|shown| shown.map(|shown| (no_servers && shown.server, is_favorite(&shown, &favorites))))
        .collect();
    let marks = read.unwrap_or_else(|| {
        if UNREADABLE.swap(1, Ordering::Relaxed) == 0 {
            crate::log("expressions", "WARN", "an emoji autocomplete result does not read as one; leaving them as they are");
        }
        vec![(false, false); count]
    });
    let arranged = arrange(&marks, length);
    // SAFETY: the drop takes a record by pointer, as Phoenix calls it.
    let drop: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(drop) };
    // The kept records, in their new order, then back over the old ones.
    let mut kept = vec![0u8; arranged.order.len() * stride];
    for (slot, &index) in arranged.order.iter().enumerate() {
        // SAFETY: each kept record is copied out once.
        unsafe { std::ptr::copy_nonoverlapping((pointer + index * stride) as *const u8, kept[slot * stride..].as_mut_ptr(), stride) };
    }
    for &index in &arranged.dropped {
        // SAFETY: each record not kept is dropped once, then forgotten.
        unsafe { drop(pointer + index * stride) };
    }
    // SAFETY: the kept records go back as the Vec's first ones; the rest
    // were dropped.
    unsafe {
        std::ptr::copy_nonoverlapping(kept.as_ptr(), pointer as *mut u8, kept.len());
        std::ptr::write((out + 16) as *mut usize, arranged.order.len());
    }
    if arranged.removed > 0 || arranged.raised > 0 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_secs()).unwrap_or_default();
        if LOGGED.swap(now, Ordering::Relaxed) != now {
            if arranged.removed > 0 {
                crate::log("expressions", "INFO", &format!("left {} server emojis out of emoji autocomplete", arranged.removed));
            }
            if arranged.raised > 0 {
                crate::log("expressions", "INFO", &format!("put {} favourite emojis first in emoji autocomplete", arranged.raised));
            }
        }
    }
}

/// What becomes of the results.
#[derive(Debug, PartialEq, Eq)]
struct Arranged {
    /// The results kept, by their old index, in their new order.
    order: Vec<usize>,
    /// The results dropped.
    dropped: Vec<usize>,
    /// How many were left out as server emojis.
    removed: usize,
    /// How many favourites moved up.
    raised: usize,
}

/// Arranges results marked `(left out, favourite)`: the ones not left out,
/// favourites first, each group in its own order, at most `length` of them.
fn arrange(marks: &[(bool, bool)], length: usize) -> Arranged {
    let kept: Vec<usize> = (0..marks.len()).filter(|&index| !marks[index].0).collect();
    let (mut order, rest): (Vec<usize>, Vec<usize>) = kept.iter().partition(|&&index| marks[index].1);
    let raised = order.iter().enumerate().filter(|&(slot, &index)| kept[slot] != index).count();
    order.extend(rest);
    let cut = order.split_off(order.len().min(length));
    let mut dropped: Vec<usize> = (0..marks.len()).filter(|&index| marks[index].0).chain(cut).collect();
    dropped.sort_unstable();
    Arranged { order, dropped, removed: marks.iter().filter(|mark| mark.0).count(), raised }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rules() {
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("  "), Ok(None));
        assert_eq!(parse("{}"), Ok(Some(Rules::default())));
        assert_eq!(parse(r#"{"emoji_autocomplete": {"servers": "none"}}"#), Ok(Some(Rules { no_server_emojis: true, ..Rules::default() })));
        assert_eq!(parse(r#"{"emoji_autocomplete": {"servers": "all"}}"#), Ok(Some(Rules::default())));
        assert_eq!(parse(r#"{"emoji_autocomplete": {}}"#), Ok(Some(Rules::default())));
        assert_eq!(parse(r#"{"emoji_autocomplete": {"favorites": "first"}}"#), Ok(Some(Rules { favorites_first: true, ..Rules::default() })));
        assert!(parse(r#"{"emoji_autocomplete": {"favorites": "last"}}"#).is_err());
        assert!(parse(r#"{"emoji_autocomplete": {"servers": "some"}}"#).is_err());
        assert_eq!(parse(r#"{"gif_picker": {"pick": "insert"}}"#), Ok(Some(Rules { gif_insert: true, ..Rules::default() })));
        assert_eq!(parse(r#"{"gif_picker": {"pick": "send"}}"#), Ok(Some(Rules::default())));
        assert!(parse(r#"{"gif_picker": {"pick": "drop"}}"#).is_err());
        assert_eq!(parse(r#"{"sticker_picker": {"pick": "insert"}}"#), Ok(Some(Rules { sticker_insert: true, ..Rules::default() })));
        assert!(parse(r#"{"sticker_shop": {}}"#).is_err());
        assert!(parse("[]").is_err());
    }

    #[test]
    fn leaves_out_and_keeps_the_list_length() {
        let marks = [(true, false), (false, false), (true, false), (false, false), (false, false), (false, false)];
        let arranged = arrange(&marks, 2);
        assert_eq!(arranged, Arranged { order: vec![1, 3], dropped: vec![0, 2, 4, 5], removed: 2, raised: 0 });
    }

    #[test]
    fn puts_favourites_first() {
        let marks = [(false, false), (false, true), (true, true), (false, false), (false, true)];
        let arranged = arrange(&marks, usize::MAX);
        assert_eq!(arranged, Arranged { order: vec![1, 4, 0, 3], dropped: vec![2], removed: 1, raised: 2 });
        let arranged = arrange(&[(false, true), (false, false)], 1);
        assert_eq!(arranged, Arranged { order: vec![0], dropped: vec![1], removed: 0, raised: 0 });
    }

    #[test]
    fn leaves_unicode_results_in_place() {
        let arranged = arrange(&[(false, false); 5], usize::MAX);
        assert_eq!(arranged, Arranged { order: vec![0, 1, 2, 3, 4], dropped: vec![], removed: 0, raised: 0 });
    }

    #[test]
    fn favourites_name_emojis_by_id_or_name() {
        let favorites = vec!["skull".to_owned(), "1159424761869369354".to_owned(), "😀".to_owned()];
        assert!(is_favorite(&Shown { server: false, id: 0, name: "skull", text: "💀" }, &favorites));
        assert!(is_favorite(&Shown { server: false, id: 0, name: "grinning", text: "😀" }, &favorites));
        assert!(!is_favorite(&Shown { server: false, id: 0, name: "smile", text: "😄" }, &favorites));
        assert!(is_favorite(&Shown { server: true, id: 1159424761869369354, name: "pog", text: "<:pog:1159424761869369354>" }, &favorites));
        assert!(!is_favorite(&Shown { server: true, id: 7, name: "skull", text: "<:skull:7>" }, &favorites));
    }

    #[test]
    fn rules_combine_and_go_with_their_plugin() {
        // Kept on any build; one without the autocomplete says so.
        let missing = set(901, r#"{"emoji_autocomplete": {"servers": "none"}}"#).expect("kept");
        assert_eq!(missing.is_empty(), crate::tweaks::status(EMOJI_AUTOCOMPLETE_TWEAK.title).is_ok());
        assert!(missing.iter().all(|(feature, why)| *feature == "emoji autocomplete" && !why.is_empty()));
        assert_eq!(set(902, "{bad"), Err(INVALID_ARGUMENT));
        assert_eq!(set(903, "{}"), Ok(Vec::new()));
        revoke(901);
        revoke(903);
        assert_eq!(NO_SERVERS.load(Ordering::Relaxed), 0);
    }

    /// Finds the sites in the installed Phoenix and in every kept build.
    /// `sites::tests::locates_every_target_build` already finds them in the
    /// newest; this also reads the installed one, which takes memory and
    /// time the timing tests run beside it do not have.
    #[test]
    #[ignore = "reads two whole Phoenix builds; run with --ignored"]
    fn finds_the_emoji_search_in_every_build() {
        let mut paths: Vec<std::path::PathBuf> =
            protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").map(|(_, path)| path).collect();
        paths.extend(protoncord_hook::location::installed());
        paths.extend(std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from));
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            check(&image, &sites).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            let stride = find_stride(&image, sites[0]).unwrap();
            // Both ways to the search lead to the same one, where the
            // autocomplete's file is named.
            if !code::source_functions(&image, AUTOCOMPLETE_SOURCE).is_empty() {
                assert_eq!(search_by_file(&image), Ok(sites[0]), "{}", path.display());
            }
            eprintln!(
                "{}: search {:#x} cut {:#x} drop {:#x} size {stride:#x}",
                path.display(),
                sites[0] - image.base(),
                sites[1] - image.base(),
                sites[2] - image.base()
            );
        }
    }
}
