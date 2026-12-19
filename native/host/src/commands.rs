//! Plugins' slash commands (`protoncord.commands`): commands that Phoenix
//! lists in its slash-command autocomplete beside its own built-in ones,
//! and that run in the plugin when the user sends them.
//!
//! Phoenix keeps its built-in commands (`/shrug`, `/tableflip`, `/me` ...)
//! as a static table of records, one `0x58` bytes each: availability,
//! name, translation key, description, options, a flag and the command's
//! number. Every function that lists them, and the one that recognises a
//! typed `/name text`, walks that table from its start to its end. The
//! host copies the table into memory of its own beside Phoenix's image,
//! with room for plugins' commands after the built-in ones, and points
//! those functions at the copy. A slot without a command, or with one
//! whose plugin has gone, is answered as unavailable by Phoenix's own
//! availability check, which the host answers for its slots.
//!
//! When a command is sent, Phoenix runs the built-in command by name. The
//! host answers for its commands: Phoenix's name lookup, the lookup of
//! whether an option is required, and the run itself, whose options the
//! host takes from Phoenix's option parser as it parses them. The plugin's
//! answer becomes Phoenix's own: text to send, as `/shrug` sends its text,
//! or a notice shown to the user alone.
//!
//! Phoenix 2.0.101989 parses typed commands with a loop counting down the
//! records left instead of a matcher called once per record, keeps a built-in
//! command's flag behind a pointer that its name lookup reads through a
//! getter, and gives the availability check two more arguments. Since
//! 2.0.101321 the run wraps its answer in `Ok` (see [`Output`]).

use crate::{code, log, sites::Site, tweaks::Tweak};
use iced_x86::{Code, FlowControl, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Slash commands",
    sites: &SITES,
    find,
    check,
    install,
};

/// Consumers of the table that walk it as an iterator, at most this many.
const LISTS: usize = 10;
const SITES: [&str; 8 + LISTS] = [
    "commands_table",
    "commands_parse",
    "commands_parse_caller",
    "commands_available",
    "commands_builtin_name",
    "commands_option_required",
    "commands_execute",
    "commands_options",
    "commands_list_0",
    "commands_list_1",
    "commands_list_2",
    "commands_list_3",
    "commands_list_4",
    "commands_list_5",
    "commands_list_6",
    "commands_list_7",
    "commands_list_8",
    "commands_list_9",
];
const TABLE: usize = 0;
const PARSE: usize = 1;
const PARSE_CALLER: usize = 2;
const AVAILABLE: usize = 3;
const BUILTIN_NAME: usize = 4;
const OPTION_REQUIRED: usize = 5;
const EXECUTE: usize = 6;
const OPTIONS: usize = 7;
const FIRST_LIST: usize = 8;

// A command record.
const RECORD: usize = 0x58;
const KIND: usize = 0x00;
const PAYLOAD: usize = 0x08;
const NAME: usize = 0x10;
const KEY: usize = 0x20;
const TEXT: usize = 0x30;
const OPTION_LIST: usize = 0x40;
const OPTION_COUNT: usize = 0x48;
/// 1 for the commands that act on the message being written.
const SHOWN: usize = 0x50;
/// The command's number: its ID is `-` and this.
const NUMBER: usize = 0x51;

// An option record, the same size.
const OPTION_NAME: usize = 0x20;
const OPTION_KEY: usize = 0x30;
const OPTION_TEXT: usize = 0x40;
const OPTION_REQUIRED_FLAG: usize = 0x50;
const OPTION_HAS_REQUIRED: usize = 0x51;
const OPTION_TYPE: usize = 0x54;

/// The availability the host answers for: a record whose kind is this is
/// one of the host's slots, numbered by its payload.
const HOST_KIND: u64 = 0x5043_4d44;
/// Commands plugins can have at once, all together.
pub(crate) const SLOTS: usize = 128;
/// A slot a plugin gave up is reused only after this, so a list Phoenix
/// was building from it when it went has long finished.
const QUARANTINE: Duration = Duration::from_secs(10);
/// The first number given to the host's slots, far above Phoenix's own.
const FIRST_NUMBER: usize = 0x80;
/// The translation key of every plugin command and option: none, so
/// Phoenix shows the description as written.
const NO_KEY: &str = "PROTONNCORD_PLUGIN_COMMAND";

/// Option types, as Discord numbers them.
pub(crate) const OPTION_STRING: u8 = 3;
pub(crate) const OPTION_INTEGER: u8 = 4;

// ---------------------------------------------------------------------------
// Finding the sites.

fn text(image: &Image, at: usize) -> Option<&[u8]> {
    let (pointer, length) = (image.read_usize(at)?, image.read_usize(at + 8)?);
    if length > 4096 {
        return None;
    }
    if length == 0 {
        return Some(&[]);
    }
    image.read(pointer, length)
}

/// Whether `at` holds one of Phoenix's built-in command records.
fn is_record(image: &Image, at: usize) -> bool {
    let name = text(image, at + NAME);
    let key = text(image, at + KEY);
    let description = text(image, at + TEXT);
    let count = image.read_usize(at + OPTION_COUNT);
    let (Some(name), Some(key), Some(_), Some(count)) = (name, key, description, count) else {
        return false;
    };
    let options_ok = count == 0
        || (count <= 25
            && image.read_usize(at + OPTION_LIST).is_some_and(|list| image.read(list, count * RECORD).is_some()));
    (1..=32).contains(&name.len())
        && name.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(byte))
        && !key.is_empty()
        && key.iter().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
        && options_ok
        && image.read(at + NUMBER, 1).is_some_and(|number| number[0] != 0)
}

/// Every table of built-in command records: (start, count). Phoenix keeps
/// more than one copy; each holds `/shrug`.
fn tables(image: &Image) -> Vec<(usize, usize)> {
    let mut found = BTreeSet::new();
    for key in image.find_data(b"COMMAND_SHRUG_DESCRIPTION") {
        for pointer in image.find_data(&(key as u64).to_le_bytes()) {
            let Some(mut start) = pointer.checked_sub(KEY) else { continue };
            if !is_record(image, start) {
                continue;
            }
            while is_record(image, start - RECORD) {
                start -= RECORD;
            }
            let mut count = 0;
            while is_record(image, start + count * RECORD) {
                count += 1;
            }
            found.insert((start, count));
        }
    }
    found.into_iter().collect()
}

/// The `lea r64, [rip + target]` at `at`, if that is what is there.
fn lea_of(image: &Image, at: usize) -> Option<(usize, usize)> {
    let bytes = image.read(at, 16)?;
    let instruction = code::instructions(bytes, at).next()?;
    (instruction.code() == Code::Lea_r64_m && instruction.is_ip_rel_memory_operand())
        .then(|| (instruction.ip_rel_memory_address() as usize, instruction.len()))
}

/// The `lea` of `end` among the few instructions after the `lea` of the
/// table's start at `at`: the two ends of an iterator over the table.
fn paired_end(image: &Image, at: usize, end: usize) -> Option<usize> {
    let bytes = image.read(at, 0x30)?;
    code::instructions(bytes, at)
        .take(4)
        .skip(1)
        .find(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && instruction.ip_rel_memory_address() as usize == end
        })
        .map(|instruction| instruction.ip() as usize)
}

/// In the function holding `at`, the `cmp r64, size` that bounds a walk
/// over the table and every `lea` of its end.
fn parse_bounds(image: &Image, at: usize, size: usize, end: usize) -> Option<(usize, Vec<usize>)> {
    let (start, _) = image.function(at)?;
    let body = code::function(image, start)?;
    let compare = body.iter().find(|instruction| {
        instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register().size() == 8
            && instruction.op1_kind() == OpKind::Immediate32to64
            && instruction.immediate(1) as usize == size
    })?;
    let ends: Vec<usize> = body
        .iter()
        .filter(|instruction| {
            instruction.code() == Code::Lea_r64_m
                && instruction.is_ip_rel_memory_operand()
                && instruction.ip_rel_memory_address() as usize == end
        })
        .map(|instruction| instruction.ip() as usize)
        .collect();
    (!ends.is_empty()).then(|| (compare.ip() as usize, ends))
}

/// The parse of typed commands where the compiler unrolled its walk over
/// the table (Phoenix 2498): one function that calls a matcher once for
/// each record, the record its fourth argument. Returns (parse, matcher).
fn unrolled_parse(image: &Image, start: usize, count: usize) -> Option<(usize, usize)> {
    let records: Vec<usize> = (0..count).map(|index| start + index * RECORD).collect();
    let mut by_function: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (target, at) in image.lea_references(&records) {
        if let Some((function, _)) = image.function(at) {
            by_function.entry(function).or_default().insert(target);
        }
    }
    let mut found = Vec::new();
    for (function, seen) in by_function {
        if seen.len() + 1 < count {
            continue;
        }
        let Some(body) = code::function(image, function) else { continue };
        // Calls whose fourth argument was just loaded with a record.
        let mut matchers: BTreeMap<usize, usize> = BTreeMap::new();
        for (index, instruction) in body.iter().enumerate() {
            if instruction.mnemonic() != Mnemonic::Call || instruction.op0_kind() != OpKind::NearBranch64 {
                continue;
            }
            let loaded = body[index.saturating_sub(6)..index].iter().any(|before| {
                before.code() == Code::Lea_r64_m
                    && before.op0_register() == Register::R9
                    && before.is_ip_rel_memory_operand()
                    && records.contains(&(before.ip_rel_memory_address() as usize))
            });
            if loaded {
                *matchers.entry(instruction.near_branch64() as usize).or_default() += 1;
            }
        }
        if let Some((&matcher, &calls)) = matchers.iter().max_by_key(|(_, calls)| **calls)
            && calls + 2 >= count
        {
            found.push((function, matcher));
        }
    }
    match found[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// The parse of typed commands as a countdown over the table (2.0.101989):
/// `mov r32, (count - 1) * size` beside the `lea` of the table's start at
/// `at`, then a loop that steps the record (`add r64, size`) and the bytes
/// left (`add r64, -size`) until those are `-size` (`cmp r64, -size`).
/// After a match it goes on through the records left, counted from those
/// bytes. Returns the `mov`.
fn countdown(image: &Image, at: usize, count: usize) -> Option<usize> {
    let (start, _) = image.function(at)?;
    let body = code::function(image, start)?;
    let index = body.iter().position(|instruction| instruction.ip() as usize == at)?;
    let record = body[index].op0_register();
    let bytes_left = (count.checked_sub(1)? * RECORD) as u64;
    let counter = body[index.saturating_sub(4)..(index + 5).min(body.len())].iter().find(|instruction| {
        instruction.code() == Code::Mov_r32_imm32 && u64::from(instruction.immediate32()) == bytes_left
    })?;
    let left = counter.op0_register().full_register();
    let by = |instruction: &Instruction, code: Code, register: Register, value: i64| {
        instruction.code() == code
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == register
            && instruction.immediate(1) as i64 == value
    };
    let size = RECORD as i64;
    let steps = body.iter().any(|instruction| by(instruction, Code::Add_rm64_imm8, record, size));
    let counts = body.iter().any(|instruction| by(instruction, Code::Add_rm64_imm8, left, -size));
    let ends = body.iter().any(|instruction| by(instruction, Code::Cmp_rm64_imm8, left, -size));
    (steps && counts && ends).then(|| counter.ip() as usize)
}

/// Options that only Phoenix's run of built-in commands reads by name:
/// `/nick`'s and `/ban`'s.
const RUN_OPTIONS: [&[u8]; 2] = [b"new_nick", b"delete_messages"];

/// The functions that format `unknown command /{}` (until 2.0.100863), or
/// that read the options in [`RUN_OPTIONS`]. Phoenix's run of a built-in
/// command by its name is the one whose caller also looks up the name of a
/// built-in command.
fn find_execute(image: &Image) -> Result<(usize, usize), String> {
    let mut functions = BTreeSet::new();
    for hit in image.find_data(b"unknown command /\xc0") {
        // A format template: its length, then its text.
        let template = hit - 1;
        if image.read(template, 1) != Some(&[17]) {
            continue;
        }
        for (_, at) in image.lea_references(&[template]) {
            if let Some((start, _)) = image.function(at) {
                functions.insert(start);
            }
        }
    }
    let readers: Vec<BTreeSet<usize>> = RUN_OPTIONS
        .iter()
        .map(|name| {
            image
                .lea_references(&image.find_data(name))
                .into_iter()
                .filter_map(|(_, at)| image.function(at).map(|(start, _)| start))
                .collect()
        })
        .collect();
    if let [nick, ban] = &readers[..] {
        functions.extend(nick.intersection(ban));
    }
    let mut found = Vec::new();
    for function in functions {
        let mut lookups = BTreeSet::new();
        for (_, at) in image.call_references(&[function]) {
            let Some((caller, _)) = image.function(at) else { continue };
            for target in code::call_targets(image, caller).unwrap_or_default() {
                if builtin_name_shape(image, target).is_some() {
                    lookups.insert(target);
                }
            }
        }
        if let [lookup] = lookups.into_iter().collect::<Vec<_>>()[..] {
            found.push((function, lookup));
        }
    }
    match found[..] {
        [one] => Ok(one),
        ref other => Err(format!("found {} functions running built-in commands, not 1", other.len())),
    }
}

/// How Phoenix's `fn(&ApplicationCommand) -> Option<&'static str>`, the
/// built-in name of a command, reads the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NameShape {
    /// The pointer the flag is behind (2.0.101989), or none when the flag
    /// is in the command itself.
    through: Option<usize>,
    /// The flag that is 1 for a built-in command.
    flag: usize,
    /// The command's name: its pointer and length.
    pointer: usize,
    length: usize,
    /// Where the lookup goes on after its first two instructions, when the
    /// host replaces those by hand (the lookup has no unwind data); none
    /// when the lookup is hooked whole.
    resume: Option<usize>,
}

/// The built-in name lookup at `at`, in either shape.
fn builtin_name_shape(image: &Image, at: usize) -> Option<NameShape> {
    flag_name_shape(image, at).or_else(|| getter_name_shape(image, at))
}

/// Until 2.0.101652: `cmp qword ptr [rcx + flag], 1; jne none` at `at`,
/// then the name read from the command into `rax:rdx`.
fn flag_name_shape(image: &Image, at: usize) -> Option<NameShape> {
    let bytes = image.read(at, 0x40)?;
    let body: Vec<_> = code::instructions(bytes, at).take(8).collect();
    let compare = body.first()?;
    let branch = body.get(1)?;
    if compare.code() != Code::Cmp_rm64_imm8
        || compare.memory_base() != Register::RCX
        || compare.immediate(1) != 1
        || branch.code() != Code::Jne_rel32_64
        || branch.next_ip() as usize != at + 14
    {
        return None;
    }
    // The branch for "not a built-in" answers none: `xor eax, eax; ret`.
    if image.read(branch.near_branch64() as usize, 3) != Some(&[0x31, 0xc0, 0xc3]) {
        return None;
    }
    let flag = code::displacement(compare, Register::RCX)?;
    let loads: Vec<(Register, usize)> = body[2..]
        .iter()
        .filter(|instruction| instruction.code() == Code::Mov_r64_rm64 && instruction.memory_base() == Register::RCX)
        .filter_map(|instruction| Some((instruction.op0_register(), code::displacement(instruction, Register::RCX)?)))
        .collect();
    let pointer = loads.iter().find(|(register, _)| *register == Register::RAX)?.1;
    let length = loads.iter().find(|(register, _)| *register == Register::RDX)?.1;
    (length == pointer + 8).then_some(NameShape { through: None, flag, pointer, length, resume: Some(at + 14) })
}

/// 2.0.101989: the command moved its flag behind a pointer, which a getter
/// reads (`mov rax, [rcx + through]; mov rax, [rax + flag]; ret`). The
/// lookup keeps the command (`mov reg, rcx`), calls the getter,
/// `cmp rax, 1; jne none`, then reads the name's length and its pointer
/// from the command. It has unwind data and is hooked whole.
fn getter_name_shape(image: &Image, at: usize) -> Option<NameShape> {
    let bytes = image.read(at, 0x40)?;
    let body: Vec<_> = code::instructions(bytes, at).take(14).collect();
    let call = body.iter().position(|instruction| instruction.mnemonic() == Mnemonic::Call)?;
    // Only the prologue and the copy of the command come before the call.
    if body[..call].iter().any(|instruction| !matches!(instruction.mnemonic(), Mnemonic::Push | Mnemonic::Sub | Mnemonic::Mov)) {
        return None;
    }
    let kept = body[..call]
        .iter()
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RCX
        })?
        .op0_register();
    if body[call].op0_kind() != OpKind::NearBranch64 {
        return None;
    }
    let (through, flag) = getter_reads(image, body[call].near_branch64() as usize)?;
    let compare = body.get(call + 1)?;
    let branch = body.get(call + 2)?;
    if compare.code() != Code::Cmp_rm64_imm8
        || compare.op0_kind() != OpKind::Register
        || compare.op0_register() != Register::RAX
        || compare.immediate(1) != 1
        || !matches!(branch.code(), Code::Jne_rel32_64 | Code::Jne_rel8_64)
    {
        return None;
    }
    // The branch for "not a built-in" answers none: `xor eax, eax`.
    if image.read(branch.near_branch64() as usize, 2) != Some(&[0x31, 0xc0]) {
        return None;
    }
    // The length first, for the switch on it; then the pointer.
    let loads: Vec<usize> = body[call + 3..]
        .iter()
        .filter(|instruction| instruction.code() == Code::Mov_r64_rm64)
        .filter_map(|instruction| code::displacement(instruction, kept))
        .collect();
    let [length, pointer, ..] = loads[..] else { return None };
    (length == pointer + 8).then_some(NameShape { through: Some(through), flag, pointer, length, resume: None })
}

/// The getter at `at`: `mov rax, [rcx + a]; mov rax, [rax + b]; ret`.
fn getter_reads(image: &Image, at: usize) -> Option<(usize, usize)> {
    let bytes = image.read(at, 0x20)?;
    let body: Vec<_> = code::instructions(bytes, at).take(3).collect();
    let [outer, inner, ret] = &body[..] else { return None };
    let load = |instruction: &Instruction| {
        instruction.code() == Code::Mov_r64_rm64 && instruction.op0_register() == Register::RAX
    };
    if !load(outer) || !load(inner) || ret.mnemonic() != Mnemonic::Ret {
        return None;
    }
    Some((code::displacement(outer, Register::RCX)?, code::displacement(inner, Register::RAX)?))
}

/// Whether the first `length` bytes at `at` are instructions a hook can
/// move: neither branches nor RIP-relative.
fn movable(image: &Image, at: usize, length: usize) -> bool {
    let Some(bytes) = image.read(at, length + 15) else { return false };
    let mut moved = 0;
    for instruction in code::instructions(bytes, at) {
        if moved >= length {
            break;
        }
        if instruction.flow_control() != FlowControl::Next || instruction.is_ip_rel_memory_operand() {
            return false;
        }
        moved += instruction.len();
    }
    moved >= length
}

fn find(image: &Image) -> Vec<Site> {
    match find_all(image) {
        Ok(sites) => sites.into_iter().map(Ok).collect(),
        Err(why) => vec![Err(why); SITES.len()],
    }
}

fn find_all(image: &Image) -> Result<Vec<usize>, String> {
    let tables = tables(image);
    if tables.is_empty() {
        return Err("Phoenix's built-in commands are not found".into());
    }
    // The table the lists walk: one with iterators over it and a parse,
    // either a loop over the table (bounded by its size, or counting down
    // the records left) or unrolled into a matcher's calls. The parse site
    // is the loop's `lea` of the table, or the matcher.
    let mut chosen = None;
    let mut names_table = None;
    for &(start, count) in &tables {
        let end = start + count * RECORD;
        let mut lists = Vec::new();
        let mut parse = None;
        for (_, at) in image.lea_references(&[start]) {
            if paired_end(image, at, end).is_some() {
                lists.push(at);
            } else if parse_bounds(image, at, count * RECORD, end).is_some() || countdown(image, at, count).is_some() {
                parse = image.function(at).map(|(function, _)| (at, function));
            }
        }
        if parse.is_none() && !lists.is_empty() {
            parse = unrolled_parse(image, start, count).map(|(function, matcher)| (matcher, function));
        }
        match parse {
            Some(parse) if !lists.is_empty() => chosen = Some((start, count, parse, lists)),
            _ => names_table = Some((start, count)),
        }
    }
    let (table, count, (parse, parse_function), lists) =
        chosen.ok_or("no table of built-in commands is walked by Phoenix's lists")?;
    if lists.len() > LISTS {
        return Err(format!("{} lists walk the built-in commands, more than {LISTS}", lists.len()));
    }
    // Older builds keep a second table, which the option lookup reads.
    let (names, name_count) = names_table.unwrap_or((table, count));

    // The availability check loads `getBuiltInCommands`: the text itself,
    // or (2.0.101989) a `&str` kept in data that points at it.
    const AVAILABILITY_TEXT: &[u8] = b"getBuiltInCommands";
    let mut loaded = image.find_data(AVAILABILITY_TEXT);
    for hit in loaded.clone() {
        loaded.extend(
            image
                .find_data(&(hit as u64).to_le_bytes())
                .into_iter()
                .filter(|&slot| image.read_usize(slot + 8) == Some(AVAILABILITY_TEXT.len())),
        );
    }
    let mut available = BTreeSet::new();
    for (_, at) in image.lea_references(&loaded) {
        if let Some((start, _)) = image.function(at) {
            available.insert(start);
        }
    }
    let parse_calls = code::call_targets(image, parse_function).unwrap_or_default();
    let available = available
        .into_iter()
        .find(|function| parse_calls.contains(function))
        .ok_or("the availability check of built-in commands is not found")?;

    let (execute, builtin_name) = find_execute(image)?;
    // The run itself stands for options its caller parsed.
    let options = match options_of(image, execute).ok_or("the run of built-in commands changed")? {
        Options::Parser(parser) => parser,
        Options::Given => execute,
    };
    let records: Vec<usize> = (0..name_count).map(|index| names + index * RECORD).collect();
    let walkers: BTreeSet<usize> =
        lists.iter().filter_map(|&at| image.function(at).map(|(start, _)| start)).chain([parse_function]).collect();
    let mut option_required = BTreeSet::new();
    for (_, at) in image.lea_references(&records) {
        if let Some((start, _)) = image.function(at)
            && start != builtin_name
            && !walkers.contains(&start)
        {
            option_required.insert(start);
        }
    }
    let option_required = match option_required.into_iter().collect::<Vec<_>>()[..] {
        [one] => one,
        ref other => return Err(format!("found {} option lookups of built-in commands, not 1", other.len())),
    };
    let mut sites = vec![
        table,
        parse,
        parse_function,
        available,
        builtin_name,
        option_required,
        execute,
        options,
    ];
    // Unused list slots repeat the first list.
    sites.extend((0..LISTS).map(|index| lists.get(index).copied().unwrap_or(lists[0])));
    Ok(sites)
}

/// Validates an unrolled command parser `caller` against `matcher` without
/// scanning the whole image.
fn check_unrolled_parse(
    image: &Image,
    caller: usize,
    start: usize,
    count: usize,
    matcher: usize,
) -> bool {
    let Some(body) = code::function(image, caller) else {
        return false;
    };
    let end = start + count * RECORD;
    let is_record_addr = |addr: usize| {
        addr >= start && addr < end && (addr - start).is_multiple_of(RECORD)
    };
    let mut calls = 0usize;
    for (index, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() != Mnemonic::Call
            || instruction.op0_kind() != OpKind::NearBranch64
            || instruction.near_branch64() as usize != matcher
        {
            continue;
        }
        let loaded = body[index.saturating_sub(6)..index].iter().any(|before| {
            before.code() == Code::Lea_r64_m
                && before.op0_register() == Register::R9
                && before.is_ip_rel_memory_operand()
                && is_record_addr(before.ip_rel_memory_address() as usize)
        });
        if loaded {
            calls += 1;
        }
    }
    calls + 2 >= count
}

/// How Phoenix recognises a typed command.
#[derive(Debug)]
enum Parse {
    /// A loop over the table, bounded by this `cmp r64, size`.
    Loop { compare: usize },
    /// A loop over the table counting down the bytes of records left from
    /// this `mov r32, (count - 1) * size` (2.0.101989).
    Countdown { counter: usize },
    /// Unrolled: a matcher `fn(out, text, length, record)`, called first
    /// with the table's first record and then with each of the others.
    Matcher(usize),
}

/// Where the run of a built-in command puts text to send, as `/shrug`
/// does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Output {
    /// Tag 0 at +0, the `String` at +8 and the TTS flag at +0x20. A name
    /// the run does not know is an error `String` (tag -1) at +8
    /// (Phoenix 2498 to 2.0.100863).
    Bare,
    /// `Ok` (-2) at +0, then the action: tag 0 at +8, the `String` at +0x10
    /// and the TTS flag at +0x28. A name the run does not know is an error
    /// tag of its own with nothing after it (2.0.101321 on). Writing the
    /// bare form there answered an error, and read the error's missing
    /// `String` from whatever the output held.
    Wrapped,
}

/// The output's tag for an error `String`.
const ERROR: usize = usize::MAX;
/// The output's tag for `Ok`, when the action is wrapped.
const OK: usize = usize::MAX - 1;

impl Output {
    /// Where the action's tag, its text and its TTS flag are.
    fn fields(self) -> (usize, usize, usize) {
        match self {
            Self::Bare => (0, 8, 0x20),
            Self::Wrapped => (8, 0x10, 0x28),
        }
    }
}

/// How the run at `execute` answers: wrapped if it stores `Ok` (-2) at the
/// start of its output (its first argument, kept in another register), bare
/// if it only stores an error (-1) there.
fn output_of(image: &Image, execute: usize) -> Option<Output> {
    let body = code::function(image, execute)?;
    let out = body
        .iter()
        .take(16)
        .find(|instruction| {
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register() == Register::RCX
        })?
        .op0_register();
    let stores = |tag: usize| {
        body.iter().any(|instruction| {
            instruction.code() == Code::Mov_rm64_imm32
                && code::displacement(instruction, out) == Some(0)
                && instruction.immediate(1) as usize == tag
        })
    };
    if stores(OK) {
        Some(Output::Wrapped)
    } else if stores(ERROR) {
        Some(Output::Bare)
    } else {
        None
    }
}

/// Refuses a function that reads more arguments than the host's detour of
/// it passes on: the original would get whatever the detour left there.
fn passes_on(image: &Image, site: usize, passes: usize, what: &str) -> Result<(), String> {
    match protoncord_hook::arguments::arguments(image, site) {
        Some(takes) if takes > passes => {
            Err(format!("the built-in commands' {what} takes {takes} arguments; the host passes on {passes}"))
        }
        _ => Ok(()),
    }
}

/// Where the run of a built-in command gets the options the user gave.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Options {
    /// From a parser it calls first, `fn(out, ..)`, which leaves
    /// `Result<Vec<Parsed>, _>` in `out`.
    Parser(usize),
    /// Parsed by its caller: a `&Vec<Parsed>`, its seventh argument
    /// (Phoenix 2498).
    Given,
}

/// How the run at `execute` gets its options. Either way it hands the
/// parsed ones to a call whose third argument is the end of their slice
/// (`lea r8, [len + len*2]; shl r8, 4`): first when they were given, or
/// right after the parser.
fn options_of(image: &Image, execute: usize) -> Option<Options> {
    let body = code::function(image, execute)?;
    let mut before = Vec::new();
    for (index, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() != Mnemonic::Call || instruction.op0_kind() != OpKind::NearBranch64 {
            continue;
        }
        let slice = body[index.saturating_sub(6)..index].iter().any(|loaded| {
            loaded.mnemonic() == Mnemonic::Shl
                && loaded.op0_kind() == OpKind::Register
                && loaded.op0_register() == Register::R8
                && loaded.op1_kind() == OpKind::Immediate8
                && loaded.immediate8() == 4
        });
        if slice {
            return match before[..] {
                [] => Some(Options::Given),
                [parser] => Some(Options::Parser(parser)),
                _ => None,
            };
        }
        before.push(instruction.near_branch64() as usize);
        if before.len() > 1 {
            return None;
        }
    }
    None
}

/// What install needs, from checked sites.
struct Plan {
    table: usize,
    count: usize,
    /// Every `lea` of the table's start, and of its end.
    starts: Vec<usize>,
    ends: Vec<usize>,
    parse: Parse,
    available: usize,
    builtin_name: usize,
    name_shape: NameShape,
    option_required: usize,
    execute: usize,
    options: Options,
    output: Output,
}

fn plan(image: &Image, sites: &[usize]) -> Result<Plan, String> {
    let table = sites[TABLE];
    if !is_record(image, table) || is_record(image, table - RECORD) {
        return Err("the table of built-in commands changed".into());
    }
    let mut count = 0;
    while is_record(image, table + count * RECORD) {
        count += 1;
    }
    let end = table + count * RECORD;
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut lists: Vec<usize> = sites[FIRST_LIST..].to_vec();
    lists.sort_unstable();
    lists.dedup();
    for at in lists {
        if lea_of(image, at).map(|(target, _)| target) != Some(table) {
            return Err("a list of built-in commands changed".into());
        }
        let paired = paired_end(image, at, end).ok_or("a list of built-in commands changed")?;
        starts.push(at);
        ends.push(paired);
    }
    let parse = if lea_of(image, sites[PARSE]).map(|(target, _)| target) == Some(table) {
        let parse = if let Some((compare, parse_ends)) = parse_bounds(image, sites[PARSE], count * RECORD, end) {
            ends.extend(parse_ends);
            Parse::Loop { compare }
        } else {
            let counter = countdown(image, sites[PARSE], count).ok_or("the parse of typed commands changed")?;
            // The count is the `mov`'s last four bytes, rewritten at install.
            let length = code::instructions(image.read(counter, 16).ok_or("the parse of typed commands changed")?, counter)
                .next()
                .ok_or("the parse of typed commands changed")?
                .len();
            if image.read(counter + length - 4, 4) != Some(&(((count - 1) * RECORD) as u32).to_le_bytes()) {
                return Err("the parse of typed commands changed".into());
            }
            Parse::Countdown { counter }
        };
        starts.push(sites[PARSE]);
        parse
    } else if image.function(sites[PARSE]).map(|(start, _)| start) == Some(sites[PARSE])
        && check_unrolled_parse(image, sites[PARSE_CALLER], table, count, sites[PARSE])
    {
        passes_on(image, sites[PARSE], 4, "matcher")?;
        Parse::Matcher(sites[PARSE])
    } else {
        return Err("the parse of typed commands changed".into());
    };
    let name_shape = builtin_name_shape(image, sites[BUILTIN_NAME]).ok_or("the built-in name lookup changed")?;
    // A lookup hooked whole takes a 5-byte jump to a relay at its start.
    if name_shape.resume.is_none()
        && (image.function(sites[BUILTIN_NAME]).map(|(start, _)| start) != Some(sites[BUILTIN_NAME])
            || !movable(image, sites[BUILTIN_NAME], 5))
    {
        return Err("the built-in name lookup cannot be hooked".into());
    }
    // Both relays keep only `rcx`, the command, across their call into the
    // host, which may change every other argument register before they go
    // on into the lookup: it must read nothing else.
    passes_on(image, sites[BUILTIN_NAME], 1, "built-in name lookup")?;
    for (site, what) in [
        (sites[AVAILABLE], "availability check"),
        (sites[OPTION_REQUIRED], "option lookup"),
        (sites[EXECUTE], "run"),
        (sites[OPTIONS], "option parser"),
    ] {
        if image.function(site).map(|(start, _)| start) != Some(site) {
            return Err(format!("the built-in commands' {what} changed"));
        }
    }
    let options = options_of(image, sites[EXECUTE]).ok_or("the run of built-in commands changed")?;
    let expected = match options {
        Options::Parser(parser) => parser,
        Options::Given => sites[EXECUTE],
    };
    if expected != sites[OPTIONS] {
        return Err("the run of built-in commands no longer parses its options as it did".into());
    }
    let output = output_of(image, sites[EXECUTE]).ok_or("the run of built-in commands answers in a new way")?;
    // What each detour passes on: the availability check takes six since
    // 2.0.101989 (four before), the run seven.
    passes_on(image, sites[AVAILABLE], 6, "availability check")?;
    passes_on(image, sites[OPTION_REQUIRED], 4, "option lookup")?;
    passes_on(image, sites[EXECUTE], 8, "run")?;
    if let Options::Parser(parser) = options {
        passes_on(image, parser, 8, "option parser")?;
    }
    Ok(Plan {
        table,
        count,
        starts,
        ends,
        parse,
        available: sites[AVAILABLE],
        builtin_name: sites[BUILTIN_NAME],
        name_shape,
        option_required: sites[OPTION_REQUIRED],
        execute: sites[EXECUTE],
        options,
        output,
    })
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    plan(image, sites).map(drop)
}

// ---------------------------------------------------------------------------
// The host's copy of the table.

struct Table {
    /// The copy's first record.
    base: usize,
    /// Phoenix's own commands, first in the copy.
    builtins: usize,
    builtin_names: BTreeSet<String>,
}

static COPY: OnceLock<Table> = OnceLock::new();
/// How the name lookup reads a command.
static NAME_SHAPE: OnceLock<NameShape> = OnceLock::new();
/// Where the name lookup continues: after its first two instructions, or
/// its trampoline where it is hooked whole.
static NAME_CONTINUE: AtomicUsize = AtomicUsize::new(0);
/// Where the run puts text to send.
static OUTPUT: OnceLock<Output> = OnceLock::new();
static NAME_FLAG: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_AVAILABLE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_OPTION_REQUIRED: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_EXECUTE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_OPTIONS: AtomicUsize = AtomicUsize::new(0);
/// Whether the run is given its options parsed, as its seventh argument.
static OPTIONS_GIVEN: AtomicBool = AtomicBool::new(false);
static ORIGINAL_MATCH: AtomicUsize = AtomicUsize::new(0);
/// Phoenix's first built-in command, where an unrolled parse starts.
static FIRST_BUILTIN: AtomicUsize = AtomicUsize::new(0);
/// Whether each slot holds a command that may be shown.
static ACTIVE: [AtomicBool; SLOTS] = [const { AtomicBool::new(false) }; SLOTS];

/// Memory within reach of a 32-bit displacement from all of the image's
/// code: just after the image.
fn allocate_near(image: &Image, size: usize) -> Option<usize> {
    const GRANULE: usize = 0x10000;
    let end = image.sections().iter().map(|section| section.address + section.len).max()?;
    let mut at = (end + GRANULE - 1) & !(GRANULE - 1);
    let limit = image.base() + 0x7000_0000;
    while at + size < limit {
        // SAFETY: asks for fresh memory at an address nothing else holds.
        let memory = unsafe { VirtualAlloc(at as *const c_void, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if !memory.is_null() {
            return Some(memory as usize);
        }
        at += GRANULE;
    }
    None
}

fn write_word(at: usize, value: usize) {
    // SAFETY: `at` is an aligned word of the host's own table.
    unsafe { (*(at as *const AtomicUsize)).store(value, Ordering::Release) };
}

fn write_text(at: usize, value: &'static [u8]) {
    // The length goes to zero first: a reader between the two writes sees
    // an empty text, never the new pointer with the old length.
    write_word(at + 8, 0);
    write_word(at, value.as_ptr() as usize);
    write_word(at + 8, value.len());
}

fn leak(text: &str) -> &'static [u8] {
    Box::leak(text.as_bytes().to_vec().into_boxed_slice())
}

/// Fills slot `index` with an empty record no list shows.
fn clear_slot(table: &Table, index: usize) {
    let record = table.base + (table.builtins + index) * RECORD;
    write_word(record + KIND, HOST_KIND as usize);
    write_word(record + PAYLOAD, index);
    write_text(record + NAME, b"");
    write_text(record + KEY, NO_KEY.as_bytes());
    write_text(record + TEXT, b"");
    write_word(record + OPTION_COUNT, 0);
    write_word(record + OPTION_LIST, 8);
    // SAFETY: the record's last word is the host's own memory.
    unsafe {
        *((record + SHOWN) as *mut u8) = 1;
        *((record + NUMBER) as *mut u8) = (FIRST_NUMBER + index) as u8;
    }
}

/// Writes `spec` into slot `index`, which no list shows while it is
/// written.
fn fill_slot(table: &Table, index: usize, spec: &Spec) {
    let record = table.base + (table.builtins + index) * RECORD;
    let options: &'static mut [[u8; RECORD]] = Box::leak(vec![[0u8; RECORD]; spec.options.len()].into_boxed_slice());
    for (option, record) in spec.options.iter().zip(options.iter_mut()) {
        let name = leak(&option.name);
        let description = leak(&option.description);
        let mut put = |at: usize, value: usize| record[at..at + 8].copy_from_slice(&value.to_le_bytes());
        put(OPTION_NAME, name.as_ptr() as usize);
        put(OPTION_NAME + 8, name.len());
        put(OPTION_KEY, NO_KEY.as_ptr() as usize);
        put(OPTION_KEY + 8, NO_KEY.len());
        put(OPTION_TEXT, description.as_ptr() as usize);
        put(OPTION_TEXT + 8, description.len());
        record[OPTION_REQUIRED_FLAG] = u8::from(option.required);
        record[OPTION_HAS_REQUIRED] = 1;
        record[OPTION_TYPE] = option.kind;
    }
    write_word(record + OPTION_COUNT, 0);
    write_word(record + OPTION_LIST, if options.is_empty() { 8 } else { options.as_ptr() as usize });
    write_word(record + OPTION_COUNT, options.len());
    write_text(record + NAME, leak(&spec.name));
    write_text(record + TEXT, leak(&spec.description));
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let plan = plan(image, sites)?;
    let total = plan.count + SLOTS;
    let base = allocate_near(image, total * RECORD).ok_or("no memory near Phoenix's image for the commands")?;
    let original = image.read(plan.table, plan.count * RECORD).ok_or("the built-in commands are unreadable")?;
    // SAFETY: the copy is `total` fresh records long.
    unsafe { std::ptr::copy_nonoverlapping(original.as_ptr(), base as *mut u8, original.len()) };
    let builtin_names = (0..plan.count)
        .filter_map(|index| text(image, plan.table + index * RECORD + NAME))
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    let table = Table { base, builtins: plan.count, builtin_names };
    for index in 0..SLOTS {
        clear_slot(&table, index);
    }
    let end = base + total * RECORD;
    // Point Phoenix at the copy. Each `lea` keeps its length and register;
    // only the displacement changes.
    let retarget = |at: usize, target: usize| -> Result<(), String> {
        let (_, length) = lea_of(image, at).ok_or("a list of built-in commands changed")?;
        let displacement = i32::try_from(target as i64 - (at + length) as i64)
            .map_err(|_| "the copy of the commands is out of reach")?;
        // SAFETY: before Phoenix's entry point; the displacement is the
        // `lea`'s last four bytes.
        unsafe { image.patch(at + length - 4, &displacement.to_le_bytes()) }
    };
    for &at in &plan.starts {
        retarget(at, base)?;
    }
    for &at in &plan.ends {
        retarget(at, end)?;
    }
    match plan.parse {
        Parse::Loop { compare } => {
            let size = u32::try_from(total * RECORD).map_err(|_| "too many commands")?;
            // `cmp r64, imm32`: the immediate is the last four bytes.
            let compare_length = code::instructions(image.read(compare, 16).ok_or("unreadable")?, compare)
                .next()
                .ok_or("the parse of typed commands changed")?
                .len();
            // SAFETY: as above.
            unsafe { image.patch(compare + compare_length - 4, &size.to_le_bytes())? };
        }
        Parse::Countdown { counter } => {
            let left = u32::try_from((total - 1) * RECORD).map_err(|_| "too many commands")?;
            // `mov r32, imm32`: the immediate is the last four bytes.
            let counter_length = code::instructions(image.read(counter, 16).ok_or("unreadable")?, counter)
                .next()
                .ok_or("the parse of typed commands changed")?
                .len();
            // SAFETY: as above.
            unsafe { image.patch(counter + counter_length - 4, &left.to_le_bytes())? };
        }
        Parse::Matcher(matcher) => {
            FIRST_BUILTIN.store(plan.table, Ordering::Release);
            // SAFETY: before Phoenix's entry point; the detour has the
            // matcher's signature.
            let original = unsafe { protoncord_hook::hook(image, matcher, protoncord_hook::Detour::of(matches as unsafe extern "win64" fn(_, _, _, _) -> _))? };
            ORIGINAL_MATCH.store(original, Ordering::Release);
        }
    }
    let _ = COPY.set(table);
    let _ = NAME_SHAPE.set(plan.name_shape);
    let _ = OUTPUT.set(plan.output);
    // SAFETY: before Phoenix's entry point; each detour has its function's
    // signature. Until 2.0.101652 the name lookup has no unwind data, so its
    // first two instructions (14 bytes, checked) are replaced by hand; since
    // 2.0.101989 it has, and its first two (5 bytes, checked) move to a
    // trampoline.
    unsafe {
        let available = protoncord_hook::hook(image, plan.available, protoncord_hook::Detour::of(available as unsafe extern "win64" fn(_, _, _, _, _, _) -> _))?;
        ORIGINAL_AVAILABLE.store(available, Ordering::Release);
        let required = protoncord_hook::hook(image, plan.option_required, protoncord_hook::Detour::of(option_required as unsafe extern "win64" fn(_, _, _, _) -> _))?;
        ORIGINAL_OPTION_REQUIRED.store(required, Ordering::Release);
        let execute = protoncord_hook::hook(image, plan.execute, protoncord_hook::Detour::of(execute as unsafe extern "win64" fn(_, _, _, _, _, _, _, _) -> _))?;
        ORIGINAL_EXECUTE.store(execute, Ordering::Release);
        match plan.options {
            Options::Parser(parser) => {
                let options = protoncord_hook::hook(image, parser, protoncord_hook::Detour::of(parse_options as unsafe extern "win64" fn(_, _, _, _, _, _, _, _) -> _))?;
                ORIGINAL_OPTIONS.store(options, Ordering::Release);
            }
            Options::Given => OPTIONS_GIVEN.store(true, Ordering::Release),
        }
        match plan.name_shape.resume {
            Some(resume) => {
                NAME_FLAG.store(plan.name_shape.flag, Ordering::Release);
                NAME_CONTINUE.store(resume, Ordering::Release);
                let mut jump = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                jump[6..].copy_from_slice(&(builtin_name_entry as *const () as usize).to_le_bytes());
                image.patch(plan.builtin_name, &jump)?;
            }
            None => {
                let original = protoncord_hook::hook::hook_near(image, plan.builtin_name, protoncord_hook::Detour::from(builtin_name_hooked as *const () as usize))?;
                NAME_CONTINUE.store(original, Ordering::Release);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Plugins' commands.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OptionSpec {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) kind: u8,
    pub(crate) required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spec {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) options: Vec<OptionSpec>,
}

/// What a command's run asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Nothing,
    /// Send this text as the user, in the conversation.
    Send(String),
    /// Show this to the user alone.
    Notice(String),
}

/// Runs a command: the conversation, its name and its options as a JSON
/// object. `None` when the plugin did not answer.
pub(crate) type Handler = Arc<dyn Fn(u64, &str, &str) -> Option<Reply> + Send + Sync>;

struct Owned {
    /// The plugin's ID, for the log.
    plugin: String,
    /// The plugin's name, for the title of its notices.
    title: String,
    commands: Vec<(usize, Spec)>,
    handler: Handler,
    /// Whether it may send messages as the user.
    may_send: bool,
}

#[derive(Default)]
struct State {
    owners: BTreeMap<u64, Owned>,
    /// Slots given up, and since when.
    retired: Vec<(usize, Instant)>,
    used: BTreeSet<usize>,
}

static STATE: Mutex<State> = Mutex::new(State {
    owners: BTreeMap::new(),
    retired: Vec::new(),
    used: BTreeSet::new(),
});

/// Whether the commands are in Phoenix's lists on this build.
pub(crate) fn available_here() -> Result<(), String> {
    crate::tweaks::status(TWEAK.title)
}

/// A command or option name Discord would take: 1 to 32 lowercase
/// letters, digits, `-` and `_`.
pub(crate) fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
}

/// A description: 1 to 100 characters on one line.
pub(crate) fn valid_description(text: &str) -> bool {
    (1..=100).contains(&text.chars().count()) && !text.chars().any(char::is_control)
}

/// Why `specs` cannot be one plugin's commands.
pub(crate) fn validate(specs: &[Spec]) -> Result<(), &'static str> {
    if specs.len() > 25 {
        return Err("at most 25 commands");
    }
    let mut names = BTreeSet::new();
    for spec in specs {
        if !valid_name(&spec.name) || !valid_description(&spec.description) || !names.insert(spec.name.as_str()) {
            return Err("a command's name or description");
        }
        if spec.options.len() > 25 {
            return Err("at most 25 options");
        }
        let mut options = BTreeSet::new();
        let mut optional = false;
        for option in &spec.options {
            if !valid_name(&option.name)
                || !valid_description(&option.description)
                || !matches!(option.kind, OPTION_STRING | OPTION_INTEGER)
                || !options.insert(option.name.as_str())
                // Required options come first, as Discord has them.
                || (option.required && optional)
            {
                return Err("an option");
            }
            optional |= !option.required;
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SetError {
    Invalid(&'static str),
    /// Another plugin's command or a built-in one has the name.
    Taken(String),
    Full,
}

/// Replaces one plugin generation's commands, run by `handler`. An empty
/// list removes them. On a build whose command list was not found there is
/// nowhere for them to show: they are checked, and nothing more is done.
pub(crate) fn set(
    owner: u64,
    plugin: &str,
    title: &str,
    specs: Vec<Spec>,
    handler: Handler,
    may_send: bool,
) -> Result<(), SetError> {
    validate(&specs).map_err(SetError::Invalid)?;
    let Some(table) = COPY.get() else { return Ok(()) };
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    for spec in &specs {
        let taken_by_other = state
            .owners
            .iter()
            .any(|(other, owned)| *other != owner && owned.commands.iter().any(|(_, command)| command.name == spec.name));
        if taken_by_other || table.builtin_names.contains(&spec.name) {
            return Err(SetError::Taken(spec.name.clone()));
        }
    }
    retire(&mut state, owner);
    if specs.is_empty() {
        return Ok(());
    }
    let now = Instant::now();
    let free: Vec<usize> = (0..SLOTS)
        .filter(|index| {
            !state.used.contains(index)
                && state.retired.iter().all(|(slot, since)| slot != index || now.duration_since(*since) >= QUARANTINE)
        })
        .take(specs.len())
        .collect();
    if free.len() < specs.len() {
        return Err(SetError::Full);
    }
    let mut commands = Vec::with_capacity(specs.len());
    for (spec, index) in specs.into_iter().zip(free) {
        state.retired.retain(|(slot, _)| *slot != index);
        state.used.insert(index);
        fill_slot(table, index, &spec);
        ACTIVE[index].store(true, Ordering::Release);
        commands.push((index, spec));
    }
    let names: Vec<&str> = commands.iter().map(|(_, spec)| spec.name.as_str()).collect();
    log("commands", "INFO", &format!("{plugin} added /{}", names.join(", /")));
    state.owners.insert(owner, Owned { plugin: plugin.to_owned(), title: title.to_owned(), commands, handler, may_send });
    Ok(())
}

fn retire(state: &mut State, owner: u64) {
    let Some(owned) = state.owners.remove(&owner) else { return };
    let now = Instant::now();
    for (index, _) in owned.commands {
        ACTIVE[index].store(false, Ordering::Release);
        state.used.remove(&index);
        state.retired.push((index, now));
    }
}

/// Removes a plugin generation's commands.
pub(crate) fn revoke(owner: u64) {
    retire(&mut STATE.lock().unwrap_or_else(PoisonError::into_inner), owner);
}

/// The slot of the plugin command named `name`.
fn slot_of(name: &[u8]) -> Option<usize> {
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    state
        .owners
        .values()
        .find_map(|owned| owned.commands.iter().find(|(_, spec)| spec.name.as_bytes() == name).map(|(index, _)| *index))
}

/// A plugin's command, found by name.
struct Found {
    options: Vec<OptionSpec>,
    handler: Handler,
    may_send: bool,
    plugin: String,
    title: String,
}

/// The plugin command named `name`.
fn command(name: &[u8]) -> Option<Found> {
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    state.owners.values().find_map(|owned| {
        owned.commands.iter().find(|(_, spec)| spec.name.as_bytes() == name).map(|(_, spec)| Found {
            options: spec.options.clone(),
            handler: owned.handler.clone(),
            may_send: owned.may_send,
            plugin: owned.plugin.clone(),
            title: owned.title.clone(),
        })
    })
}

// ---------------------------------------------------------------------------
// The detours.

type Available = unsafe extern "win64" fn(usize, u64, u64, usize, usize, usize) -> u8;
type OptionRequired = unsafe extern "win64" fn(*const u8, usize, *const u8, usize) -> u8;
type Execute = unsafe extern "win64" fn(*mut u8, usize, usize, *const u8, usize, usize, usize, usize) -> *mut u8;
type ParseOptions = unsafe extern "win64" fn(*mut u8, usize, usize, usize, usize, usize, usize, usize) -> *mut u8;

fn original<T: Copy>(slot: &AtomicUsize) -> T {
    const { assert!(size_of::<T>() == size_of::<usize>()) };
    let address = slot.load(Ordering::Acquire);
    // SAFETY: the slot holds the trampoline of a function of type `T`,
    // stored before the detour could run.
    unsafe { std::mem::transmute_copy::<usize, T>(&address) }
}

/// Phoenix's check whether a built-in command may be used here. The host
/// answers for its slots: shown while they hold a command. Since
/// 2.0.101989 the check takes two more arguments on the stack (a word and
/// a byte, with the conversation the key of a lookup); they are passed on
/// as they came, and earlier builds ignore them.
unsafe extern "win64" fn available(store: usize, kind: u64, payload: u64, channel: usize, e: usize, f: usize) -> u8 {
    if kind == HOST_KIND {
        return ACTIVE
            .get(payload as usize)
            .is_some_and(|active| active.load(Ordering::Acquire))
            .into();
    }
    // SAFETY: forwards the original arguments.
    unsafe { original::<Available>(&ORIGINAL_AVAILABLE)(store, kind, payload, channel, e, f) }
}

type Match = unsafe extern "win64" fn(*mut usize, *const u8, usize, usize) -> *mut usize;

/// An unrolled parse's matcher: `out` gets the record if `text` names it.
/// Asked about Phoenix's first command, it first tries the host's slots in
/// use, so a plugin's command is found as a built-in one; the parse then
/// goes on through the rest and keeps the longest name that matches.
unsafe extern "win64" fn matches(out: *mut usize, text: *const u8, length: usize, record: usize) -> *mut usize {
    let original = original::<Match>(&ORIGINAL_MATCH);
    if record == FIRST_BUILTIN.load(Ordering::Acquire)
        && let Some(table) = COPY.get()
    {
        for (index, active) in ACTIVE.iter().enumerate() {
            if !active.load(Ordering::Acquire) {
                continue;
            }
            // SAFETY: Phoenix's arguments, with one of the host's records.
            let result = unsafe { original(out, text, length, table.base + (table.builtins + index) * RECORD) };
            // SAFETY: the matcher wrote its answer to `out`.
            if unsafe { *out } != 0 {
                return result;
            }
        }
    }
    // SAFETY: forwards the original arguments.
    unsafe { original(out, text, length, record) }
}

/// Whether a built-in command's option is required (0 or 1), or 2 when it
/// has no such option.
unsafe extern "win64" fn option_required(name: *const u8, length: usize, option: *const u8, option_length: usize) -> u8 {
    let answer = std::panic::catch_unwind(|| {
        // SAFETY: Phoenix lends both names for the call.
        let (name, option) = unsafe {
            (std::slice::from_raw_parts(name, length), std::slice::from_raw_parts(option, option_length))
        };
        command(name).map(|found| {
            found
                .options
                .iter()
                .find(|spec| spec.name.as_bytes() == option)
                .map_or(2, |spec| u8::from(spec.required))
        })
    });
    match answer {
        Ok(Some(answer)) => answer,
        // SAFETY: forwards the original arguments.
        _ => unsafe { original::<OptionRequired>(&ORIGINAL_OPTION_REQUIRED)(name, length, option, option_length) },
    }
}

/// The built-in name of the command at `command`, when it is a plugin's:
/// the address of its name's pointer and length in the host's table.
extern "win64" fn plugin_name(application_command: usize) -> usize {
    use protoncord_hook::memory::read_usize;
    std::panic::catch_unwind(|| {
        let shape = NAME_SHAPE.get()?;
        let holder = match shape.through {
            Some(through) => read_usize(application_command + through)?,
            None => application_command,
        };
        if read_usize(holder + shape.flag)? != 1 {
            return None;
        }
        let (pointer, length) =
            (read_usize(application_command + shape.pointer)?, read_usize(application_command + shape.length)?);
        if length == 0 || length > 32 {
            return None;
        }
        let name = protoncord_hook::memory::read(pointer, length)?;
        let index = slot_of(&name)?;
        let table = COPY.get()?;
        Some(table.base + (table.builtins + index) * RECORD + NAME)
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// Phoenix's `fn(&ApplicationCommand) -> Option<&'static str>`, the
/// built-in name of a command, answered in `rax:rdx`. A plugin's command
/// answers its name; anything else continues into Phoenix's lookup, whose
/// first two instructions this repeats.
#[unsafe(naked)]
unsafe extern "C" fn builtin_name_entry() {
    std::arch::naked_asm!(
        "push rcx",
        "sub rsp, 0x20",
        "call {lookup}",
        "add rsp, 0x20",
        "pop rcx",
        "test rax, rax",
        "jz 2f",
        "mov rdx, [rax + 8]",
        "mov rax, [rax]",
        "ret",
        "2:",
        "mov rax, [rip + {flag}]",
        "cmp qword ptr [rcx + rax], 1",
        "jne 3f",
        "jmp qword ptr [rip + {next}]",
        "3:",
        "xor eax, eax",
        "ret",
        lookup = sym plugin_name,
        flag = sym NAME_FLAG,
        next = sym NAME_CONTINUE,
    )
}

/// The same for a lookup hooked whole (2.0.101989): anything but a
/// plugin's command continues into the lookup's trampoline, with `rcx` as
/// it came.
#[unsafe(naked)]
unsafe extern "C" fn builtin_name_hooked() {
    std::arch::naked_asm!(
        "push rcx",
        "sub rsp, 0x20",
        "call {lookup}",
        "add rsp, 0x20",
        "pop rcx",
        "test rax, rax",
        "jz 2f",
        "mov rdx, [rax + 8]",
        "mov rax, [rax]",
        "ret",
        "2:",
        "jmp qword ptr [rip + {next}]",
        lookup = sym plugin_name,
        next = sym NAME_CONTINUE,
    )
}

/// An option's value as the plugin gets it.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Text(String),
    Integer(i64),
}

thread_local! {
    /// The options Phoenix parsed for the plugin command being run on this
    /// thread.
    static PARSED: RefCell<Option<Vec<(String, Value)>>> = const { RefCell::new(None) };
}

/// Where Phoenix's parser leaves its options: `Result<Vec<Parsed>, _>`,
/// 0 for success, then the `Vec`.
fn read_parsed(out: usize) -> Option<Vec<(String, Value)>> {
    if protoncord_hook::memory::read_usize(out)? != 0 {
        return None;
    }
    read_options(out + 8)
}

/// Parsed options: a `Vec` (capacity, pointer, length) of 0x30-byte
/// entries, the name `String` and then the value. A value whose first word
/// is a `String`'s capacity is text; `i64::MIN` there is an integer.
fn read_options(vec: usize) -> Option<Vec<(String, Value)>> {
    use protoncord_hook::memory::read_usize;
    let (pointer, count) = (read_usize(vec + 8)?, read_usize(vec + 0x10)?);
    if count > 25 {
        return None;
    }
    let mut values = Vec::new();
    for index in 0..count {
        let entry = pointer + index * 0x30;
        let Some(name) = crate::send::text_at(entry) else { continue };
        let tag = read_usize(entry + 0x18)?;
        let value = if tag as i64 >= 0 {
            let text = crate::send::text_at(entry + 0x18)?;
            Value::Text(text.trim().to_owned())
        } else if tag == 1 << 63 {
            Value::Integer(read_usize(entry + 0x20)? as i64)
        } else {
            log("commands", "WARN", &format!("option {name} has a kind of value the host does not read ({tag:#x})"));
            continue;
        };
        values.push((name, value));
    }
    Some(values)
}

unsafe extern "win64" fn parse_options(
    out: *mut u8,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
    g: usize,
    h: usize,
) -> *mut u8 {
    // SAFETY: forwards the original arguments.
    let result = unsafe { original::<ParseOptions>(&ORIGINAL_OPTIONS)(out, b, c, d, e, f, g, h) };
    let _ = std::panic::catch_unwind(|| {
        PARSED.with(|parsed| {
            let mut parsed = parsed.borrow_mut();
            if parsed.is_some() {
                *parsed = Some(read_parsed(out as usize).unwrap_or_default());
            }
        });
    });
    result
}

/// The action that sends text, as `/shrug` does: its tag (see [`Output`]).
const SEND_TEXT: usize = 0;

/// Puts `text` in the `String` at `at`: in the buffer of the `String`
/// already there when `reuse` says there is one and the text fits, and
/// otherwise in a new one from Phoenix's allocator (the old one is left).
fn put_string(at: usize, text: &str, reuse: bool) -> bool {
    use protoncord_hook::memory::read_usize;
    let old = if reuse { read_usize(at).zip(read_usize(at + 8)) } else { None };
    let (capacity, pointer) = if let Some((capacity, pointer)) = old
        && text.len() <= capacity
        && pointer > 0x10000
    {
        (capacity, pointer)
    } else if text.is_empty() {
        (0, 1)
    } else {
        let Some(buffer) = crate::settings::phoenix_alloc(text.len()) else { return false };
        (text.len(), buffer as usize)
    };
    // SAFETY: the buffer holds `capacity >= text.len()` bytes of Phoenix's
    // heap, and the `String` is the run's own output.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), pointer as *mut u8, text.len());
        *(at as *mut usize) = capacity;
        *((at + 8) as *mut usize) = pointer;
        *((at + 16) as *mut usize) = text.len();
    }
    true
}

/// The last command run: Phoenix runs a command two or three times for one
/// send, from the places that handle the message box, so the plugin is
/// asked once and its answer reused for the same command and options.
static LAST: Mutex<Option<(Instant, String, String, Reply)>> = Mutex::new(None);
/// How long an answer is reused for.
const SAME_SEND: Duration = Duration::from_millis(1500);

/// The plugin's answer to `/name` with `options`: the one it gave for the
/// same command a moment ago, or a new one.
fn answer(found: &Found, channel: u64, name: &str, options: &str) -> Reply {
    let now = Instant::now();
    let last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, last_name, last_options, reply)) = last.as_ref()
        && now.duration_since(*at) < SAME_SEND
        && last_name == name
        && last_options == options
    {
        return reply.clone();
    }
    drop(last);
    let plugin = &found.plugin;
    let reply = match (found.handler)(channel, name, options) {
        Some(Reply::Send(text)) if !found.may_send => {
            log("commands", "WARN", &format!("{plugin} may not send messages; /{name} sent nothing"));
            Reply::Notice(text)
        }
        Some(reply) => reply,
        None => {
            log("commands", "WARN", &format!("{plugin} did not answer /{name}"));
            Reply::Nothing
        }
    };
    match &reply {
        Reply::Send(_) => log("commands", "INFO", &format!("{plugin} ran /{name}: sending its text")),
        Reply::Notice(text) => {
            log("commands", "INFO", &format!("{plugin} ran /{name}: a notice"));
            show_notice(&found.title, name, text);
        }
        Reply::Nothing => log("commands", "INFO", &format!("{plugin} ran /{name}")),
    }
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some((now, name.to_owned(), options.to_owned(), reply.clone()));
    reply
}

/// Shows a command's notice in a window of its own, on a thread of its own:
/// Phoenix's thread is not kept waiting, and the window is the user's to
/// close.
fn show_notice(title: &str, name: &str, text: &str) {
    let title = format!("/{name} - {title} (plugin)");
    let text = text.to_owned();
    let spawned = std::thread::Builder::new().name("command notice".into()).spawn(move || {
        if let Err(error) = crate::desktop::show(&title, &text, false, &[], None, &|| true) {
            log("commands", "WARN", &format!("cannot show a command's notice: {error:?}"));
        }
    });
    if let Err(error) = spawned {
        log("commands", "WARN", &format!("cannot show a command's notice: {error}"));
    }
}

unsafe extern "win64" fn execute(
    out: *mut u8,
    b: usize,
    c: usize,
    name: *const u8,
    length: usize,
    f: usize,
    g: usize,
    h: usize,
) -> *mut u8 {
    let found = std::panic::catch_unwind(|| {
        // SAFETY: Phoenix lends the name for the call.
        command(unsafe { std::slice::from_raw_parts(name, length) })
    })
    .ok()
    .flatten();
    let Some(found) = found else {
        // SAFETY: forwards the original arguments.
        return unsafe { original::<Execute>(&ORIGINAL_EXECUTE)(out, b, c, name, length, f, g, h) };
    };
    let given = OPTIONS_GIVEN.load(Ordering::Acquire);
    let given = if given { std::panic::catch_unwind(|| read_options(g)).ok().flatten() } else { None };
    PARSED.with(|parsed| *parsed.borrow_mut() = Some(Vec::new()));
    // Phoenix parses the options (where its caller has not), then finds no
    // built-in command of the name and answers an error, which is replaced
    // below: with an error `String` where the text goes (bare), or with an
    // error that has no text at all (wrapped, 2.0.101321 on).
    // SAFETY: forwards the original arguments.
    let result = unsafe { original::<Execute>(&ORIGINAL_EXECUTE)(out, b, c, name, length, f, g, h) };
    let parsed = PARSED.with(|parsed| parsed.borrow_mut().take());
    let parsed = given.or(parsed).unwrap_or_default();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: as above.
        let name = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name, length) }).into_owned();
        let mut object = serde_json::Map::new();
        for option in &found.options {
            match parsed.iter().find(|(parsed, _)| *parsed == option.name) {
                Some((_, Value::Text(text))) => object.insert(option.name.clone(), text.clone().into()),
                Some((_, Value::Integer(number))) => object.insert(option.name.clone(), (*number).into()),
                None => None,
            };
        }
        let options = serde_json::Value::Object(object).to_string();
        // Nothing to send leaves the run's text empty: Phoenix sends no
        // empty message, and clears the message box as for one it sent.
        // Phoenix's run is given the conversation third.
        let text = match answer(&found, c as u64, &name, &options) {
            Reply::Send(text) => text,
            Reply::Notice(_) | Reply::Nothing => String::new(),
        };
        let out = out as usize;
        let Some(&output) = OUTPUT.get() else { return };
        let (tag, at, spoken) = output.fields();
        // Only a bare error has a `String` where the text goes; any other
        // answer (a wrapped one's error has no text at all) gets a new one.
        let reuse = output == Output::Bare && protoncord_hook::memory::read_usize(out) == Some(ERROR);
        if put_string(out + at, &text, reuse) {
            // SAFETY: the run's output, as Phoenix's `/shrug` fills it.
            unsafe {
                *((out + tag) as *mut usize) = SEND_TEXT;
                *((out + spoken) as *mut usize) = 0;
                if output == Output::Wrapped {
                    *(out as *mut usize) = OK;
                }
            }
        }
    }));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed_phoenix() -> Option<Image> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
        let path = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from).or_else(|| {
            protoncord_hook::location::installed()
        });
        let path = path.filter(|path| path.is_file())?;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: maps and relocates the image without running its code.
        let base = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), DONT_RESOLVE_DLL_REFERENCES) };
        assert!(!base.is_null());
        // SAFETY: the module stays mapped for the rest of the test process.
        Some(unsafe { Image::at(base as usize) }.unwrap())
    }

    fn finds_and_plans(image: &Image, what: &str) -> Result<(), String> {
        let sites = find_all(image).map_err(|error| format!("{what}: {error}"))?;
        let rvas: Vec<String> = sites.iter().map(|site| format!("{:x}", site - image.base())).collect();
        eprintln!("{what}: commands sites {rvas:?}");
        let plan = plan(image, &sites).map_err(|error| format!("{what}: {error}"))?;
        eprintln!(
            "{what}: parse {:?}, name {:?}, options {:?}, output {:?}",
            plan.parse, plan.name_shape, plan.options, plan.output
        );
        assert!(plan.count >= 10, "{what}: only {} built-in commands", plan.count);
        // Every `lea` of the start has one of the end, but for a countdown's.
        let countdown = usize::from(matches!(plan.parse, Parse::Countdown { .. }));
        assert_eq!(plan.starts.len(), plan.ends.len() + countdown);
        Ok(())
    }

    /// Finds and checks the sites on the installed Phoenix, mapped without
    /// running any of its code, and on every Windows x64 build kept for
    /// the tests (docs/platforms.md), read offline. Older releases kept for
    /// the upgrade check are reported, not required.
    #[test]
    fn finds_the_commands_on_every_windows_build() {
        match installed_phoenix() {
            Some(image) => finds_and_plans(&image, "installed").unwrap_or_else(|error| panic!("{error}")),
            None => eprintln!("Phoenix is not installed; skipping it"),
        }
        let newest: Vec<std::path::PathBuf> = protoncord_hook::builds::all()
            .into_iter()
            .filter(|(target, _)| target == "win-x64")
            .map(|(_, path)| path)
            .collect();
        for path in &newest {
            let image = Image::open(path, None).unwrap();
            finds_and_plans(&image, &path.display().to_string()).unwrap_or_else(|error| panic!("{error}"));
        }
        for (_, path) in protoncord_hook::builds::windows_history() {
            if !newest.contains(&path) {
                let image = Image::open(&path, None).unwrap();
                if let Err(error) = finds_and_plans(&image, &path.display().to_string()) {
                    eprintln!("{error}");
                }
            }
        }
    }

    #[test]
    fn names_and_options_are_checked() {
        let option = |name: &str, required| OptionSpec {
            name: name.into(),
            description: "An option".into(),
            kind: OPTION_STRING,
            required,
        };
        let spec = |name: &str, options| Spec { name: name.into(), description: "A command".into(), options };
        assert!(validate(&[spec("lenny", vec![])]).is_ok());
        assert!(validate(&[spec("Lenny", vec![])]).is_err());
        assert!(validate(&[spec("two words", vec![])]).is_err());
        assert!(validate(&[spec(&"x".repeat(33), vec![])]).is_err());
        assert!(validate(&[spec("a", vec![]), spec("a", vec![])]).is_err());
        assert!(validate(&[spec("a", vec![option("first", true), option("second", false)])]).is_ok());
        assert!(validate(&[spec("a", vec![option("first", false), option("second", true)])]).is_err());
        assert!(validate(&[spec("a", vec![option("same", false), option("same", false)])]).is_err());
        let mut boolean = option("flag", false);
        boolean.kind = 5;
        assert!(validate(&[spec("a", vec![boolean])]).is_err());
    }
}

