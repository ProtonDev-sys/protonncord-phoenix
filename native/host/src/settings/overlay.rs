//! Finds what a dialog over the whole window needs of Phoenix's GPUI beyond
//! the page builders: an element drawn after everything else, a `Div` that
//! takes the mouse from what is under it, and a `Div` that scrolls.
//!
//! Each is found by itself, and a dialog is drawn without what was not
//! found. Everything starts from `Div`'s `AnyElement` constructor, which
//! the page builders already locate: it stores the vtable of GPUI's element
//! methods, and those lead to the rest.

use super::locate::unique;
use crate::{
    code::{self, Value},
    sites::Site,
};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use std::collections::{HashMap, HashSet};

/// GPUI's source file of `Deferred`, as its panic locations name it. The
/// build's own separators are mixed, so both are known.
const DEFERRED_SOURCES: [&[u8]; 2] = [b"elements\\deferred.rs", b"elements/deferred.rs"];

/// An element vtable is drop, size and alignment, then `inner_element`,
/// `request_layout`, `prepaint`, `paint` and `layout_as_root`.
const REQUEST_LAYOUT: usize = 4;
const PREPAINT: usize = 5;

/// `ElementId::Name(SharedString)`, with the string 8 bytes in. An
/// `Option<ElementId>` is 40 bytes, and `None` is a tag no variant has.
pub(crate) const ELEMENT_NAME: u8 = 2;
pub(crate) const ELEMENT_NAME_STRING: usize = 8;
const ELEMENT_ID_SIZE: usize = 0x28;
const NO_ELEMENT_ID: u8 = 0xff;

pub(crate) struct Overlay {
    /// `AnyElement::new::<Deferred>(out, deferred)`. A `Deferred` is its
    /// child, an `AnyElement`, then its priority.
    pub(crate) deferred: Result<usize, String>,
    /// `Interactivity::hitbox_behavior`, a byte: 1 blocks the mouse.
    pub(crate) hitbox_behavior: Result<usize, String>,
    /// `Window::insert_hitbox(out, window, &bounds, behavior)`, which is
    /// given that byte with where the element was laid out.
    pub(crate) insert_hitbox: Result<usize, String>,
    /// `Interactivity::element_id`, an `Option<ElementId>`.
    pub(crate) element_id: Result<usize, String>,
    /// Mana `Button`'s `full_width` flag, a byte: 1 has the button fill
    /// the width it is given.
    pub(crate) full_width: Result<usize, String>,
    /// Mana `Button`'s size, a byte: 1 is small, 2 the default.
    pub(crate) button_size: Result<usize, String>,
}

/// Where the `jmp rel32` at `address` goes, or `address` itself: some of
/// GPUI's functions are reached through such a stub.
pub(super) fn through_jump(image: &Image, address: usize) -> usize {
    match image.read(address, 1) {
        Some([0xe9]) => image.rel32(address + 1).unwrap_or(address),
        _ => address,
    }
}

/// The vtable an `AnyElement` constructor leaves in its result: `lea reg,
/// [vtable]`, then `mov [out + 0x10], reg`.
pub(super) fn stored_vtable(image: &Image, constructor: usize) -> Option<usize> {
    let body = code::function(image, constructor)?;
    body.windows(2)
        .find_map(|window| {
            let [load, store] = window else { return None };
            (load.code() == Code::Lea_r64_m
                && load.is_ip_rel_memory_operand()
                && store.code() == Code::Mov_rm64_r64
                && store.op0_kind() == OpKind::Memory
                && store.op1_register() == load.op0_register()
                && !matches!(store.memory_base(), Register::RSP | Register::RBP)
                && code::displacement(store, store.memory_base()) == Some(0x10))
            .then(|| load.ip_rel_memory_address() as usize)
        })
        // Alignment 8, and code where its methods are.
        .filter(|&vtable| {
            image.read_usize(vtable + 16) == Some(8) && method(image, vtable, PREPAINT).is_some()
        })
}

fn method(image: &Image, vtable: usize, slot: usize) -> Option<usize> {
    image
        .read_usize(vtable + slot * 8)
        .filter(|&function| image.is_code(function))
        .map(|function| through_jump(image, function))
}

fn div_method(image: &Image, into_any: usize, slot: usize) -> Result<usize, String> {
    stored_vtable(image, through_jump(image, into_any))
        .and_then(|vtable| method(image, vtable, slot))
        .ok_or_else(|| "Div's element methods are not where its constructor says".to_owned())
}

fn in_deferred_source(image: &Image, function: usize) -> bool {
    DEFERRED_SOURCES.iter().any(|source| code::names_source(image, function, source))
}

/// Whether `constructor` makes an `AnyElement` of a `Deferred`: the
/// `prepaint` it stores, or what that calls, is in `Deferred`'s source.
fn is_deferred(image: &Image, constructor: usize) -> bool {
    let Some(prepaint) = stored_vtable(image, constructor).and_then(|vtable| method(image, vtable, PREPAINT))
    else {
        return false;
    };
    in_deferred_source(image, prepaint)
        || code::call_targets(image, prepaint)
            .is_some_and(|targets| targets.into_iter().any(|target| in_deferred_source(image, target)))
}

/// `AnyElement::new::<Deferred>`. Every element's constructor allocates in
/// the frame's arena, through one function that takes a closure in the
/// caller's frame and the closure's vtable: the constructors are its
/// callers.
pub(crate) fn find_deferred(image: &Image, into_any: usize) -> Site {
    let body = code::function(image, through_jump(image, into_any)).ok_or("Div's element constructor is unmapped")?;
    let arena = unique(
        code::calls(&body)
            .iter()
            .filter(|call| matches!(call.args[0], Value::Frame(..)) && matches!(call.args[1], Value::Static(_)))
            .map(|call| call.target)
            .collect(),
        "element arena",
    )?;
    let mut constructors: Vec<usize> = image
        .call_references(&[arena])
        .into_iter()
        .filter_map(|(_, at)| image.function(at).map(|(start, _)| start))
        .collect();
    constructors.sort_unstable();
    constructors.dedup();
    unique(
        constructors.into_iter().filter(|&constructor| is_deferred(image, constructor)).collect(),
        "Deferred element constructor",
    )
}

fn deferred_at(image: &Image, site: usize) -> Result<usize, String> {
    is_deferred(image, site).then_some(site).ok_or_else(|| "Deferred element constructor changed".to_owned())
}

/// The byte of an `Interactivity` of `size` bytes that `body` passes on as
/// a hitbox's behaviour, if it is where an element's hitbox is inserted:
/// `should_insert_hitbox` answers in `al`, and on yes that byte is the
/// fourth argument of `insert_hitbox`.
fn hitbox_byte(body: &[Instruction], size: usize) -> Option<usize> {
    hitbox_pass(body, size).map(|(offset, _)| offset)
}

/// That byte, and which instruction of `body` loads it for the call.
fn hitbox_pass(body: &[Instruction], size: usize) -> Option<(usize, usize)> {
    body.iter().enumerate().find_map(|(index, instruction)| {
        (instruction.code() == Code::Movzx_r32_rm8
            && instruction.op0_register() == Register::R9D
            && instruction.op1_kind() == OpKind::Memory
            && !matches!(instruction.memory_base(), Register::RSP | Register::RBP | Register::RIP))
        .then_some(())?;
        let offset = code::displacement(instruction, instruction.memory_base()).filter(|&offset| offset < size)?;
        let asked = body[index.saturating_sub(8)..index].iter().any(|before| {
            before.code() == Code::Test_rm8_r8
                && before.op0_register() == Register::AL
                && before.op1_register() == Register::AL
        });
        let passed = body[index + 1..].iter().take(6).any(|after| after.mnemonic() == Mnemonic::Call);
        (asked && passed).then_some((offset, index))
    })
}

/// Where a `Hitbox` keeps its bounds and its behaviour. What the element's
/// parents leave to be seen of it lies between the two, which is where
/// `placed.rs` reads it.
const HITBOX_BOUNDS: usize = 8;
const HITBOX_BEHAVIOR: usize = 0x28;

/// Whether `body` is `Window::insert_hitbox(out, window, &bounds,
/// behavior)`: it copies the sixteen bytes `r8` points at into the
/// hitbox's bounds, and the byte in `r9` into its behaviour.
fn inserts_hitbox(body: &[Instruction]) -> bool {
    // Each argument is kept in another register as the function starts.
    let kept = |argument: Register| {
        body.iter().take(16).find_map(|instruction| {
            (instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op1_register().full_register() == argument)
                .then(|| instruction.op0_register().full_register())
        })
    };
    let (Some(out), Some(behavior)) = (kept(Register::RCX), kept(Register::R9)) else {
        return false;
    };
    // The bounds are read through `r8` itself, or since 2.0.101989 through
    // the register it is kept in.
    let pointers = [Some(Register::R8), kept(Register::R8)];
    let bounds = body.iter().find_map(|instruction| {
        (is_vector_move(instruction)
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Memory
            && pointers.into_iter().flatten().any(|pointer| code::displacement(instruction, pointer) == Some(0)))
        .then(|| instruction.op0_register())
    });
    let Some(bounds) = bounds else { return false };
    let stores_bounds = body.iter().any(|instruction| {
        is_vector_move(instruction)
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == bounds
            && code::displacement(instruction, out) == Some(HITBOX_BOUNDS)
    });
    let stores_behavior = body.iter().any(|instruction| {
        instruction.code() == Code::Mov_rm8_r8
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_register().full_register() == behavior
            && code::displacement(instruction, out) == Some(HITBOX_BEHAVIOR)
    });
    stores_bounds && stores_behavior
}

/// `Window::insert_hitbox`: what the hitbox insertion at `site` calls with
/// the element's behaviour.
fn insert_hitbox_at(image: &Image, site: usize, div_new: usize) -> Result<usize, String> {
    let (_, size) = interactivity(image, div_new)?;
    let body = code::function(image, site).ok_or("the hitbox insertion is unmapped")?;
    let (_, index) = hitbox_pass(&body, size).ok_or("hitbox insertion changed")?;
    let target = body[index + 1..]
        .iter()
        .take(6)
        .find(|after| after.mnemonic() == Mnemonic::Call && after.op0_kind() == OpKind::NearBranch64)
        .map(|call| through_jump(image, call.near_branch64() as usize))
        .ok_or("the hitbox insertion calls nothing Phoenix names")?;
    code::function(image, target)
        .is_some_and(|body| inserts_hitbox(&body))
        .then_some(target)
        .ok_or_else(|| "Window::insert_hitbox changed".to_owned())
}

/// How far below `Div`'s `prepaint` its hitbox is inserted, with room to
/// spare, and how much of Phoenix that reaches.
const DEPTH: usize = 12;
const REACH: usize = 4096;
const LONGEST: usize = 0x1000;

/// The function that inserts a `Div`'s hitbox, found by following calls
/// down from `Div`'s `prepaint`.
pub(crate) fn find_hitbox(image: &Image, into_any: usize, div_new: usize) -> Site {
    let (_, size) = interactivity(image, div_new)?;
    let prepaint = div_method(image, into_any, PREPAINT)?;
    let mut seen: HashSet<usize> = HashSet::from([prepaint]);
    let mut level = vec![prepaint];
    let mut found = Vec::new();
    for _ in 0..DEPTH {
        let mut next = Vec::new();
        for function in level {
            if image.function(function).is_none_or(|(start, end)| start != function || end - start > LONGEST) {
                continue;
            }
            let Some(body) = code::function(image, function) else { continue };
            if hitbox_byte(&body, size).is_some() {
                found.push(function);
            }
            for call in code::calls(&body) {
                if seen.len() < REACH && seen.insert(call.target) {
                    next.push(call.target);
                }
            }
        }
        level = next;
    }
    found.sort_unstable();
    unique(found, "hitbox insertion")
}

/// `Interactivity::default` and `Interactivity`'s size, from `Div::new`:
/// it makes one in its frame and copies it to the heap.
fn interactivity(image: &Image, div_new: usize) -> Result<(usize, usize), String> {
    let body = code::function(image, div_new).ok_or("Div::new is unmapped")?;
    code::calls(&body)
        .windows(2)
        .find_map(|window| {
            let [make, copy] = window else { return None };
            let Value::Immediate(size) = copy.args[2] else { return None };
            (matches!(make.args[0], Value::Frame(..)) && copy.args[1] == make.args[0] && (0x100..0x2000).contains(&size))
                .then_some((make.target, size as usize))
        })
        .ok_or_else(|| "Div::new does not make an Interactivity".to_owned())
}

/// The byte at `offset` of the value the function at `default` makes, if
/// the function stores a constant there.
fn default_byte(image: &Image, default: usize, offset: usize) -> Option<u8> {
    stored_byte(&code::function(image, default)?, offset)
}

/// Sixteen bytes of a store, each known or not.
type Bytes = [Option<u8>; 16];

fn bytes_of(value: u64) -> Bytes {
    let mut bytes = [Some(0); 16];
    for (byte, value) in bytes.iter_mut().zip(value.to_le_bytes()) {
        *byte = Some(value);
    }
    bytes
}

fn is_vector_move(instruction: &Instruction) -> bool {
    matches!(instruction.mnemonic(), Mnemonic::Movups | Mnemonic::Movaps | Mnemonic::Movdqu | Mnemonic::Movdqa)
}

/// The constant `body` leaves at `offset` of the value it is given in rcx
/// to fill, if it leaves one: stored there from an immediate, a register
/// holding one, or a vector register, zeroed or loaded from constants the
/// function put in its own frame first.
fn stored_byte(body: &[Instruction], offset: usize) -> Option<u8> {
    // The value arrives in rcx and is kept in another register.
    let out = body.iter().take(16).find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::RCX)
            .then(|| instruction.op0_register())
    })?;
    let in_frame = |instruction: &Instruction| {
        (matches!(instruction.memory_base(), Register::RBP | Register::RSP)
            && instruction.memory_index() == Register::None)
            .then(|| (instruction.memory_base(), instruction.memory_displacement64() as i64))
    };
    let mut constants: HashMap<Register, u64> = HashMap::new();
    let mut vectors: HashMap<Register, Bytes> = HashMap::new();
    // What the function has put in its frame, byte by byte. A callee is
    // not given these to change: they are copied out, never pointed at.
    let mut frame: HashMap<(Register, i64), u8> = HashMap::new();
    let mut byte = None;
    for instruction in body {
        if instruction.mnemonic() == Mnemonic::Call {
            constants.clear();
            vectors.clear();
            continue;
        }
        if instruction.op0_kind() == OpKind::Memory {
            let size = instruction.memory_size().size().min(16);
            let stored: Option<Bytes> = match instruction.code() {
                Code::Mov_rm8_imm8 | Code::Mov_rm16_imm16 | Code::Mov_rm32_imm32 | Code::Mov_rm64_imm32 => {
                    Some(bytes_of(instruction.immediate(1)))
                }
                Code::Mov_rm64_r64 => constants.get(&instruction.op1_register()).map(|&value| bytes_of(value)),
                _ if is_vector_move(instruction) => vectors.get(&instruction.op1_register()).copied(),
                _ => None,
            };
            if let Some(at) = code::displacement(instruction, out)
                && let Some(within) = offset.checked_sub(at)
                && within < size
            {
                // A store this does not follow leaves the byte unknown.
                byte = stored.and_then(|bytes| bytes[within]);
            }
            if let Some((base, at)) = in_frame(instruction) {
                for index in 0..size {
                    match stored.and_then(|bytes| bytes[index]) {
                        Some(value) => frame.insert((base, at + index as i64), value),
                        None => frame.remove(&(base, at + index as i64)),
                    };
                }
            }
            continue;
        }
        if instruction.op0_kind() != OpKind::Register {
            continue;
        }
        let written = instruction.op0_register();
        constants.remove(&written.full_register());
        vectors.remove(&written);
        match instruction.code() {
            Code::Mov_r64_imm64 | Code::Mov_r32_imm32 => {
                constants.insert(written.full_register(), instruction.immediate(1));
            }
            Code::Xorps_xmm_xmmm128 | Code::Pxor_xmm_xmmm128
                if instruction.op1_kind() == OpKind::Register && written == instruction.op1_register() =>
            {
                vectors.insert(written, [Some(0); 16]);
            }
            _ if is_vector_move(instruction) && instruction.op1_kind() == OpKind::Memory => {
                if let Some((base, at)) = in_frame(instruction) {
                    let mut bytes = [None; 16];
                    for (index, byte) in bytes.iter_mut().enumerate() {
                        *byte = frame.get(&(base, at + index as i64)).copied();
                    }
                    vectors.insert(written, bytes);
                }
            }
            _ => {}
        }
    }
    byte
}

/// `Interactivity::hitbox_behavior`, which is `Normal`, zero, in a new
/// `Div`.
fn hitbox_at(image: &Image, site: usize, div_new: usize) -> Result<usize, String> {
    let (default, size) = interactivity(image, div_new)?;
    let offset = code::function(image, site)
        .and_then(|body| hitbox_byte(&body, size))
        .ok_or("hitbox insertion changed")?;
    match default_byte(image, default, offset) {
        Some(0) => Ok(offset),
        _ => Err("a new Div's hitbox behaviour is not known to be Normal".into()),
    }
}

/// Whether the function at `clone` clones an `ElementId` whose variant
/// [`ELEMENT_NAME`] holds a `SharedString` [`ELEMENT_NAME_STRING`] bytes
/// in: it switches on the tag through a table, and that case asks whether
/// the string is the reference-counted kind.
fn names_by_string(image: &Image, clone: usize) -> bool {
    let Some(body) = code::function(image, clone) else {
        return false;
    };
    let table = body.windows(2).find_map(|window| {
        let [load, index] = window else { return None };
        (load.code() == Code::Lea_r64_m
            && load.is_ip_rel_memory_operand()
            && index.code() == Code::Movsxd_r64_rm32
            && index.memory_base() == load.op0_register()
            && index.memory_index_scale() == 4)
            .then(|| load.ip_rel_memory_address() as usize)
    });
    let Some(case) = table.and_then(|table| {
        let entry = image.read_u32(table + usize::from(ELEMENT_NAME) * 4)? as i32;
        table.checked_add_signed(entry as isize)
    }) else {
        return false;
    };
    image.read(case, 16).is_some_and(|bytes| {
        code::instructions(bytes, case).take(2).any(|instruction| {
            instruction.code() == Code::Cmp_rm8_imm8
                && instruction.immediate8() == super::gpui::ARC_STR
                && code::displacement(&instruction, Register::RDX) == Some(ELEMENT_NAME_STRING)
        })
    })
}

/// `Interactivity::element_id`: the first thing `Div`'s `request_layout`
/// asks of its interactivity is whether it has one, and it clones the one
/// it has. A new `Div` has none, so one can be written over it.
fn element_id(image: &Image, into_any: usize, div_new: usize) -> Result<usize, String> {
    let (default, size) = interactivity(image, div_new)?;
    let layout = div_method(image, into_any, REQUEST_LAYOUT)?;
    let body = code::function(image, layout).ok_or("Div's request_layout is unmapped")?;
    let (index, offset) = body
        .iter()
        .enumerate()
        .find_map(|(index, instruction)| {
            (instruction.code() == Code::Cmp_rm8_imm8
                && instruction.immediate8() == NO_ELEMENT_ID
                && !matches!(instruction.memory_base(), Register::RSP | Register::RBP))
            .then(|| code::displacement(instruction, instruction.memory_base()))
            .flatten()
            .map(|offset| (index, offset))
        })
        .ok_or("Div's request_layout does not ask for an element ID")?;
    let clone = body[index + 1..]
        .iter()
        .take(8)
        .find(|instruction| instruction.mnemonic() == Mnemonic::Call && instruction.op0_kind() == OpKind::NearBranch64)
        .map(|call| call.near_branch64() as usize)
        .ok_or("Div's request_layout does not clone its element ID")?;
    if !names_by_string(image, clone) {
        return Err("ElementId changed".into());
    }
    if offset.checked_add(ELEMENT_ID_SIZE).is_none_or(|end| end > size) {
        return Err("the element ID is not in the Interactivity".into());
    }
    match default_byte(image, default, offset) {
        Some(NO_ELEMENT_ID) => Ok(offset),
        _ => Err("a new Div is not known to have no element ID".into()),
    }
}

/// Everything a dialog needs, from the cached sites of what took a search
/// to find. Nothing here fails the page builders.
pub(crate) fn overlay_at(
    image: &Image,
    gpui: &super::locate::Gpui,
    deferred: &Site,
    hitbox: &Site,
    (render, size): (&Site, &Site),
) -> Overlay {
    use crate::compatibility::check;
    Overlay {
        deferred: check(|| deferred_at(image, deferred.clone()?)),
        hitbox_behavior: check(|| hitbox_at(image, hitbox.clone()?, gpui.div_new)),
        insert_hitbox: check(|| insert_hitbox_at(image, hitbox.clone()?, gpui.div_new)),
        element_id: check(|| element_id(image, gpui.into_any, gpui.div_new)),
        full_width: check(|| {
            let body = code::function(image, render.clone()?).ok_or("the button render is unmapped")?;
            full_width_in(&body, gpui.button_size, gpui.button_variant)
        }),
        // The site is the offset past the image's base, so the cache moves
        // it with the base like any other: the search reads every caller.
        button_size: size.clone().and_then(|site| {
            let offset = site.wrapping_sub(image.base());
            (offset < gpui.button_size && offset != gpui.button_variant)
                .then_some(offset)
                .ok_or_else(|| "the cached button size is outside the button".to_owned())
        }),
    }
}

/// Mana `Button`'s size byte, from Phoenix's own buttons: after
/// `Button::new`, the field its callers set most, besides the variant, is
/// the size. It must be set far more often than any other. The site is the
/// offset past the image's base.
pub(crate) fn find_button_size(image: &Image, gpui: &super::locate::Gpui) -> Site {
    // How many instructions after the call the fields are set, and how
    // often the size must be set for the count to mean something.
    const AFTER: usize = 8;
    const ENOUGH: usize = 20;
    let mut counts: HashMap<usize, usize> = HashMap::new();
    for (_, site) in image.call_references(&[gpui.button_new]) {
        let Some(code) = image.read(site + 5, 64) else { continue };
        for instruction in code::instructions(code, site + 5).take(AFTER) {
            if matches!(instruction.mnemonic(), Mnemonic::Call | Mnemonic::Ret | Mnemonic::Jmp) {
                break;
            }
            let store = instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_size() == iced_x86::MemorySize::UInt8;
            // The button is addressed through whichever register the
            // caller put it in: `rax` beside a `rep movsb`, others beside
            // a `memcpy`. Not the frame itself, where other locals are.
            let base = instruction.memory_base();
            let through = base.is_gpr64() && !matches!(base, Register::RSP | Register::RBP);
            if let Some(offset) = (store && through).then(|| code::displacement(&instruction, base)).flatten()
                && offset < gpui.button_size
                && offset >= gpui.button_size.saturating_sub(0x40)
                && offset != gpui.button_variant
            {
                *counts.entry(offset).or_default() += 1;
            }
        }
    }
    let mut ranked: Vec<(usize, usize)> = counts.into_iter().map(|(offset, count)| (count, offset)).collect();
    ranked.sort_unstable_by(|a, b| b.cmp(a));
    match ranked[..] {
        [(count, offset), ..] if count >= ENOUGH && ranked.get(1).is_none_or(|&(next, _)| count >= 2 * next) => Ok(image.base() + offset),
        [(count, _), ..] => Err(format!("no field of Phoenix's buttons is set often enough to be their size ({count} times)")),
        [] => Err("Phoenix sets no field of its buttons".into()),
    }
}

/// GPUI's `relative(1.0)` as a `Length`, the width `w_full()` gives: tag 2
/// (a fraction), then 1.0's bits.
const FULL: u64 = 0x3f80_0000_0000_0002;

/// The `full_width` byte of a Mana `Button`, `size` bytes with its variant
/// at `variant`, from its render: each time it writes `w_full()` it has
/// just tested the flag through the button's pointer, alone or with
/// another. Every such test must agree, and there must be one.
///
/// Since 2.0.101989 the render keeps `w_full()` in a register once it has
/// it, and loads it first for a style of its own after reading another
/// flag into a register: only a test of a flag counts, not a load.
fn full_width_in(body: &[Instruction], size: usize, variant: usize) -> Result<usize, String> {
    // How far back the flag is read; the render copies its style between.
    const WITHIN: usize = 64;
    let mut found = HashSet::new();
    for (at, instruction) in body.iter().enumerate() {
        if instruction.code() != Code::Mov_r64_imm64 || instruction.immediate64() != FULL {
            continue;
        }
        let flag = body[at.saturating_sub(WITHIN)..at].iter().rev().find_map(|read| {
            let byte = matches!(read.mnemonic(), Mnemonic::Test | Mnemonic::And | Mnemonic::Or)
                && (0..read.op_count()).any(|operand| read.op_kind(operand) == OpKind::Memory)
                && read.memory_size() == iced_x86::MemorySize::UInt8;
            let base = read.memory_base();
            let offset = byte
                .then(|| code::displacement(read, base))
                .flatten()
                .filter(|_| base.is_gpr64() && !matches!(base, Register::RSP | Register::RBP))?;
            // In the button's last bytes, where its flags are, and not its
            // variant.
            (offset >= size.saturating_sub(0x40) && offset < size && offset != variant).then_some(offset)
        });
        if let Some(offset) = flag {
            found.insert(offset);
        }
    }
    match found.len() {
        1 => Ok(found.into_iter().next().unwrap_or_default()),
        0 => Err("the button render gives no button the full width".into()),
        _ => Err(format!("the button render reads {} flags before the full width", found.len())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hitbox_byte_is_one_passed_on_after_a_yes() {
        // test al,al; je +0x10; movzx r9d, byte [r15+0x4df]; lea rcx,[rbp+0x10]; call +0
        let code = [
            0x84, 0xc0, 0x74, 0x10, 0x45, 0x0f, 0xb6, 0x8f, 0xdf, 0x04, 0x00, 0x00, 0x48, 0x8d, 0x4d, 0x10, 0xe8, 0x00,
            0x00, 0x00, 0x00,
        ];
        let body: Vec<_> = code::instructions(&code, 0x1000).collect();
        assert_eq!(hitbox_byte(&body, 0x4e8), Some(0x4df));
        // Past the end of the Interactivity it is something else's byte.
        assert_eq!(hitbox_byte(&body, 0x400), None);
        // Without the question before it, or the call after it, it is not.
        assert_eq!(hitbox_byte(&body[2..], 0x4e8), None);
        assert_eq!(hitbox_byte(&body[..4], 0x4e8), None);
    }

    #[test]
    fn insert_hitbox_is_known_by_what_it_copies_into_the_hitbox() {
        // mov ebx,r9d; mov rsi,rcx; movups xmm9,[r8]; movups [rsi+8],xmm9;
        // mov byte [rsi+0x28],bl; mov rax,rsi; ret
        let code = [
            0x44, 0x89, 0xcb, 0x48, 0x89, 0xce, 0x45, 0x0f, 0x10, 0x08, 0x44, 0x0f, 0x11, 0x4e, 0x08, 0x88, 0x5e, 0x28,
            0x48, 0x89, 0xf0, 0xc3,
        ];
        let body: Vec<_> = code::instructions(&code, 0x1000).collect();
        assert!(inserts_hitbox(&body));
        // The behaviour stored somewhere else is another layout.
        let mut moved = code;
        moved[17] = 0x30;
        let body: Vec<_> = code::instructions(&moved, 0x1000).collect();
        assert!(!inserts_hitbox(&body));
        // Without the bounds it is another function.
        let body: Vec<_> = code::instructions(&code[..6], 0x1000).chain(code::instructions(&code[15..], 0x1000)).collect();
        assert!(!inserts_hitbox(&body));
        // As 2.0.101989 has it, the bounds read through the register r8 is
        // kept in: mov ebx,r9d; mov r14,r8; mov rsi,rcx; movups xmm6,[r14];
        // movups [rsi+8],xmm6; mov byte [rsi+0x28],bl; mov rax,rsi; ret
        let kept = [
            0x44, 0x89, 0xcb, 0x4d, 0x89, 0xc6, 0x48, 0x89, 0xce, 0x41, 0x0f, 0x10, 0x36, 0x0f, 0x11, 0x76, 0x08, 0x88,
            0x5e, 0x28, 0x48, 0x89, 0xf0, 0xc3,
        ];
        let body: Vec<_> = code::instructions(&kept, 0x1000).collect();
        assert!(inserts_hitbox(&body));
        // Read through another register, they are not the bounds.
        let mut other = kept;
        other[12] = 0x37;
        let body: Vec<_> = code::instructions(&other, 0x1000).collect();
        assert!(!inserts_hitbox(&body));
    }

    #[test]
    fn a_default_byte_is_followed_from_where_it_was_put() {
        // mov rsi,rcx; mov byte [rbp+0x258],0xff; call +0;
        // movups xmm0,[rbp+0x258]; movups [rsi+0x390],xmm0;
        // mov byte [rsi+0x10],2; xorps xmm1,xmm1; movups [rsi+0x20],xmm1;
        // movabs rax,0x0002020000000000; mov [rsi+0x4d8],rax
        let code = [
            0x48, 0x89, 0xce, 0xc6, 0x85, 0x58, 0x02, 0x00, 0x00, 0xff, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x0f, 0x10,
            0x85, 0x58, 0x02, 0x00, 0x00, 0x0f, 0x11, 0x86, 0x90, 0x03, 0x00, 0x00, 0xc6, 0x46, 0x10, 0x02, 0x0f,
            0x57, 0xc9, 0x0f, 0x11, 0x4e, 0x20, 0x48, 0xb8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x48,
            0x89, 0x86, 0xd8, 0x04, 0x00, 0x00,
        ];
        let body: Vec<_> = code::instructions(&code, 0x1000).collect();
        assert_eq!(body.len(), 10);
        // Through the frame and a vector register, across a call.
        assert_eq!(stored_byte(&body, 0x390), Some(0xff));
        // The rest of that vector was never put in the frame.
        assert_eq!(stored_byte(&body, 0x391), None);
        // An immediate, a zeroed vector, and a register holding a constant.
        assert_eq!(stored_byte(&body, 0x10), Some(2));
        assert_eq!(stored_byte(&body, 0x2f), Some(0));
        assert_eq!(stored_byte(&body, 0x4dd), Some(2));
        assert_eq!(stored_byte(&body, 0x4df), Some(0));
        // Nothing was stored there at all.
        assert_eq!(stored_byte(&body, 0x100), None);
    }
}
