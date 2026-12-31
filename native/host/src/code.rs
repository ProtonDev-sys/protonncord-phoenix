//! Small data-flow views of Phoenix functions, for locating code by what it
//! does rather than by exact bytes.

use iced_x86::{
    Code, Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess,
    OpKind, Register,
};
use protoncord_hook::Image;
use std::{
    collections::HashMap,
    sync::{Arc, PoisonError, RwLock},
};

/// What a register holds at a call, as far as a linear walk can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Value {
    Unknown,
    /// `lea reg, [rbp/rsp + disp]`: a slot in the caller's frame.
    Frame(Register, i64),
    /// `lea reg, [rip + disp]`: a static address.
    Static(usize),
    Immediate(u64),
}

/// A direct call and its first four Win64 arguments.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Call {
    pub(crate) at: usize,
    pub(crate) target: usize,
    pub(crate) args: [Value; 4],
}

const ARGS: [Register; 4] = [Register::RCX, Register::RDX, Register::R8, Register::R9];

/// Decodes `code` starting at `address`.
pub(crate) fn instructions(code: &[u8], address: usize) -> impl Iterator<Item = Instruction> + '_ {
    let mut decoder = Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE);
    std::iter::from_fn(move || decoder.can_decode().then(|| decoder.decode()))
        .filter(|instruction| !instruction.is_invalid())
}

/// A decoded function, shared by whoever asked for it.
pub(crate) type Body = Arc<Vec<Instruction>>;

/// Every function decoded while a [`KeepDecoded`] is held, by address.
static DECODED: RwLock<Option<HashMap<usize, Body>>> = RwLock::new(None);

/// Keeps each function decoded until dropped. The checks of a start ask for
/// the same functions over and over, one of them 65 times.
pub(crate) struct KeepDecoded(());

/// Only for one image at a time, and before anything runs that changes the
/// functions' code but the hooks, whose features checked it as it was.
pub(crate) fn keep_decoded() -> KeepDecoded {
    *DECODED.write().unwrap_or_else(PoisonError::into_inner) = Some(HashMap::new());
    KeepDecoded(())
}

impl Drop for KeepDecoded {
    fn drop(&mut self) {
        *DECODED.write().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// The decoded function starting at `function`.
pub(crate) fn function(image: &Image, function: usize) -> Option<Body> {
    let kept = DECODED.read().unwrap_or_else(PoisonError::into_inner);
    let keeping = kept.is_some();
    if let Some(body) = kept.as_ref().and_then(|kept| kept.get(&function)) {
        return Some(Arc::clone(body));
    }
    drop(kept);
    let code = image.function_code(function)?;
    // An instruction is four or five bytes on average.
    let mut body = Vec::with_capacity(code.len() / 4);
    body.extend(instructions(code, function));
    let body = Arc::new(body);
    if keeping && let Some(kept) = DECODED.write().unwrap_or_else(PoisonError::into_inner).as_mut() {
        kept.insert(function, Arc::clone(&body));
    }
    Some(body)
}

fn value_of(instruction: &Instruction) -> Value {
    match instruction.code() {
        Code::Lea_r64_m if instruction.is_ip_rel_memory_operand() => {
            Value::Static(instruction.ip_rel_memory_address() as usize)
        }
        Code::Lea_r64_m
            if matches!(instruction.memory_base(), Register::RBP | Register::RSP)
                && instruction.memory_index() == Register::None =>
        {
            Value::Frame(
                instruction.memory_base(),
                instruction.memory_displacement64() as i64,
            )
        }
        Code::Mov_r64_rm64 | Code::Mov_rm64_r64
            if instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && matches!(instruction.op1_register(), Register::RBP | Register::RSP) =>
        {
            Value::Frame(instruction.op1_register(), 0)
        }
        _ if instruction.mnemonic() == Mnemonic::Mov
            && matches!(
                instruction.op1_kind(),
                OpKind::Immediate8
                    | OpKind::Immediate32
                    | OpKind::Immediate32to64
                    | OpKind::Immediate64
            ) =>
        {
            Value::Immediate(instruction.immediate(1))
        }
        _ => Value::Unknown,
    }
}

/// Every direct call in `body`, with the argument registers it was given.
/// `push imm; pop reg` counts as loading that immediate.
pub(crate) fn calls(body: &[Instruction]) -> Vec<Call> {
    calls_in(body, false)
}

/// Also follows frame addresses saved in nonvolatile registers within
/// straight-line code, where they survive intervening calls.
pub(crate) fn calls_with_frame_aliases(body: &[Instruction]) -> Vec<Call> {
    calls_in(body, true)
}

fn calls_in(body: &[Instruction], track_frame_aliases: bool) -> Vec<Call> {
    const NONVOLATILE: [Register; 7] = [
        Register::RBX, Register::RSI, Register::RDI, Register::R12,
        Register::R13, Register::R14, Register::R15,
    ];
    let mut info = InstructionInfoFactory::new();
    let mut registers = [Value::Unknown; 4];
    let mut aliases = [Value::Unknown; NONVOLATILE.len()];
    let branch_targets: std::collections::HashSet<_> = if track_frame_aliases {
        body.iter()
            .filter(|instruction| {
                matches!(instruction.flow_control(), FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch)
            })
            .map(Instruction::near_branch64)
            .collect()
    } else {
        std::collections::HashSet::new()
    };
    let mut pushed = None;
    let mut found = Vec::new();
    for instruction in body {
        if track_frame_aliases && (branch_targets.contains(&instruction.ip())
            || !matches!(instruction.flow_control(), FlowControl::Next | FlowControl::Call | FlowControl::IndirectCall))
        {
            aliases.fill(Value::Unknown);
        }
        if instruction.mnemonic() == Mnemonic::Call {
            if instruction.op0_kind() == OpKind::NearBranch64 {
                found.push(Call {
                    at: instruction.ip() as usize,
                    target: instruction.near_branch64() as usize,
                    args: registers,
                });
            }
            registers = [Value::Unknown; 4];
            pushed = None;
            continue;
        }
        let value = match (instruction.mnemonic(), pushed) {
            (Mnemonic::Pop, Some(immediate)) => Value::Immediate(immediate),
            (Mnemonic::Mov, _) if track_frame_aliases
                && matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
                && instruction.op1_kind() == OpKind::Register
                && let Some(slot) = NONVOLATILE.iter().position(|&reg| reg == instruction.op1_register())
                && matches!(aliases[slot], Value::Frame(..)) => aliases[slot],
            _ => value_of(instruction),
        };
        // Only `push imm`; `push [mem]` and `push reg` carry no immediate.
        pushed = (instruction.mnemonic() == Mnemonic::Push
            && matches!(
                instruction.op0_kind(),
                OpKind::Immediate8to64 | OpKind::Immediate32to64
            ))
        .then(|| instruction.immediate(0));
        each_written(&mut info, instruction, |written| {
            if let Some(slot) = ARGS.iter().position(|&arg| arg == written) {
                registers[slot] = if instruction.op0_register().full_register() == ARGS[slot] {
                    value
                } else {
                    Value::Unknown
                };
            }
            if track_frame_aliases
                && let Some(slot) = NONVOLATILE.iter().position(|&reg| reg == written)
            {
                aliases[slot] = if instruction.op0_register() == NONVOLATILE[slot]
                    && matches!(value, Value::Frame(..))
                {
                    value
                } else {
                    Value::Unknown
                };
            }
        });
    }
    found
}

/// Calls `written` with each register, by its whole name, that
/// `instruction` writes or may write.
///
/// Asking the decoder's tables for it costs several times the decoding, and
/// nearly every instruction writes the register it names first, or none.
pub(crate) fn each_written(info: &mut InstructionInfoFactory, instruction: &Instruction, mut written: impl FnMut(Register)) {
    match instruction.mnemonic() {
        Mnemonic::Cmp | Mnemonic::Test => return,
        Mnemonic::Mov
        | Mnemonic::Lea
        | Mnemonic::Movzx
        | Mnemonic::Movsx
        | Mnemonic::Movsxd
        | Mnemonic::Add
        | Mnemonic::Sub
        | Mnemonic::And
        | Mnemonic::Or
        | Mnemonic::Xor
        | Mnemonic::Movups
        | Mnemonic::Movaps
        | Mnemonic::Movdqu
        | Mnemonic::Movdqa => {
            if instruction.op0_kind() == OpKind::Register {
                written(instruction.op0_register().full_register());
            }
            return;
        }
        _ if instruction.is_jcc_short_or_near() || instruction.is_jmp_short_or_near() => return,
        _ => {}
    }
    for used in info.info(instruction).used_registers() {
        if is_write(used.access()) {
            written(used.register().full_register());
        }
    }
}

/// The direct call targets of the function at `address`, in order.
pub(crate) fn call_targets(image: &Image, address: usize) -> Option<Vec<usize>> {
    Some(
        calls(&function(image, address)?)
            .iter()
            .map(|call| call.target)
            .collect(),
    )
}

/// Whether the function starting at `function` has a `lea` of an address
/// whose bytes start with `text`, and where.
pub(crate) fn loads_text(image: &Image, function: usize, text: &[u8]) -> Option<usize> {
    let code = image.function_code(function)?;
    // Without decoding the function, which most asked about need for
    // nothing else: `lea r64, [rip + disp32]` is REX.W, 8D, a ModRM byte
    // naming `rip`, then the displacement from the next instruction. Other
    // bytes that read so do not point at the text.
    memchr::memchr_iter(0x8d, code).find_map(|at| {
        let start = at.checked_sub(1).filter(|&start| matches!(code[start], 0x48 | 0x4c))?;
        let &[modrm, ref displacement @ ..] = code.get(at + 1..at + 6)? else { return None };
        let next = (function + at + 6) as i64;
        let target = next + i64::from(i32::from_le_bytes(displacement.try_into().ok()?));
        (modrm & 0xc7 == 0x05 && image.read(target as usize, text.len()) == Some(text)).then_some(function + start)
    })
}

/// Every `lea r64, [rip + disp]` in the function starting at `function`, as
/// `(instruction address, target)`.
pub(crate) fn function_loads(image: &Image, function: usize) -> Option<Vec<(usize, usize)>> {
    Some(
        self::function(image, function)?
            .iter()
            .filter(|instruction| {
                instruction.code() == Code::Lea_r64_m && instruction.is_ip_rel_memory_operand()
            })
            .map(|instruction| {
                (
                    instruction.ip() as usize,
                    instruction.ip_rel_memory_address() as usize,
                )
            })
            .collect(),
    )
}

/// The functions that load a panic location in a file whose path ends with
/// `source`. Paths are stored one after another, so a path starts at the
/// last `external/` before the file's name; a location is the path's
/// pointer, then its length.
pub(crate) fn source_functions(image: &Image, source: &[u8]) -> std::collections::BTreeSet<usize> {
    const PATH_START: &[u8] = b"external/";
    let mut starts = std::collections::BTreeMap::new();
    for hit in image.find_data(source) {
        let window = hit.saturating_sub(512);
        let Some(before) = image.read(window, hit - window) else { continue };
        if let Some(at) = before.windows(PATH_START.len()).rposition(|bytes| bytes == PATH_START) {
            let start = window + at;
            starts.insert(start, hit + source.len() - start);
        }
    }
    let needles: Vec<[u8; 8]> = starts.keys().map(|start| start.to_le_bytes()).collect();
    let needles: Vec<&[u8]> = needles.iter().map(|bytes| &bytes[..]).collect();
    let locations: Vec<usize> = image
        .find_data_all(&needles)
        .into_iter()
        .zip(starts.values())
        .flat_map(|(found, &length)| found.into_iter().filter(move |&at| image.read_usize(at + 8) == Some(length)))
        .collect();
    image
        .lea_references(&locations)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect()
}

/// Whether the function starting at `function` loads a panic location in a
/// source file whose path ends with `suffix`: a `core::panic::Location`
/// starts with its file name's slice.
pub(crate) fn names_source(image: &Image, function: usize, suffix: &[u8]) -> bool {
    function_loads(image, function).is_some_and(|loads| {
        loads.into_iter().any(|(_, location)| {
            let (Some(file), Some(len)) = (image.read_usize(location), image.read_usize(location + 8)) else {
                return false;
            };
            len < 512 && image.read(file, len).is_some_and(|file| file.ends_with(suffix))
        })
    })
}

/// Whether `body[index]` is the stack probe of a large frame: `call
/// __chkstk`, followed by `sub rsp, rax`. The probe keeps every register but
/// r10 and r11.
fn is_stack_probe(body: &[Instruction], index: usize) -> bool {
    body[index].mnemonic() == Mnemonic::Call
        && body.get(index + 1).is_some_and(|next| {
            next.mnemonic() == Mnemonic::Sub
                && next.op0_kind() == OpKind::Register
                && next.op0_register() == Register::RSP
                && next.op1_kind() == OpKind::Register
                && next.op1_register() == Register::RAX
        })
}

/// Which of the function's incoming argument registers (rcx, rdx, r8, r9)
/// `register` still holds a copy of just before `body[index]`, following
/// `mov reg, reg` copies from the entry. Any other write to a register, and
/// any call for the volatile ones, ends what it holds; the stack probe of a
/// large frame (`call __chkstk; sub rsp, rax`) ends only r10 and r11.
///
/// The walk follows the code's branches forwards: what comes after a
/// return or an unconditional jump is reached only by the jumps to it, so
/// an early exit's epilogue between the entry and `body[index]` does not
/// count. Where two paths meet, a register holds an argument only if it
/// does on both. Code that no forward branch reaches (a loop's head
/// reached back to, a jump table's case) is taken as the straight walk
/// from the entry has it.
pub(crate) fn argument_in(body: &[Instruction], index: usize, register: Register) -> Option<Register> {
    type Holds = Vec<(Register, Register)>;
    fn meet(into: &mut Option<Holds>, from: &Holds) {
        match into {
            Some(held) => held.retain(|pair| from.contains(pair)),
            None => *into = Some(from.clone()),
        }
    }
    let mut info = InstructionInfoFactory::new();
    let mut transfer = |holds: &mut Holds, instruction: &Instruction, probe: bool| {
        if instruction.mnemonic() == Mnemonic::Call {
            holds.retain(|&(held, _)| {
                if probe {
                    !matches!(held, Register::R10 | Register::R11)
                } else {
                    !matches!(
                        held,
                        Register::RAX | Register::RCX | Register::RDX | Register::R8 | Register::R9 | Register::R10 | Register::R11
                    )
                }
            });
            return;
        }
        let copied = (instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op1_kind() == OpKind::Register
            && instruction.op0_register().is_gpr64()
            && instruction.op1_register().is_gpr64())
        .then(|| {
            holds
                .iter()
                .find(|&&(held, _)| held == instruction.op1_register())
                .map(|&(_, argument)| argument)
        })
        .flatten();
        each_written(&mut info, instruction, |written| holds.retain(|&(held, _)| held != written));
        if let Some(argument) = copied {
            holds.push((instruction.op0_register(), argument));
        }
    };
    let entry: Holds = ARGS.iter().map(|&arg| (arg, arg)).collect();
    // The straight walk, for code no forward branch reaches.
    let mut straight = entry.clone();
    // What falls through into the next instruction, if anything does.
    let mut current = Some(entry);
    // What forward branches bring to the instructions they go to.
    let mut pending: std::collections::HashMap<u64, Option<Holds>> = std::collections::HashMap::new();
    let end = body.get(index)?.ip();
    for (at, instruction) in body[..=index].iter().enumerate() {
        let probe = is_stack_probe(body, at);
        let mut arriving = current.take();
        if let Some(Some(branched)) = pending.remove(&instruction.ip()) {
            meet(&mut arriving, &branched);
        }
        let mut holds = arriving.unwrap_or_else(|| straight.clone());
        if instruction.ip() == end {
            return holds
                .iter()
                .find(|&&(held, _)| held == register.full_register())
                .map(|&(_, argument)| argument);
        }
        transfer(&mut straight, instruction, probe);
        transfer(&mut holds, instruction, probe);
        match instruction.flow_control() {
            FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch => {
                let target = instruction.near_branch_target();
                if target > instruction.ip() && target <= end {
                    meet(pending.entry(target).or_default(), &holds);
                }
                if instruction.flow_control() == FlowControl::ConditionalBranch {
                    current = Some(holds);
                }
            }
            FlowControl::Return | FlowControl::IndirectBranch | FlowControl::Interrupt | FlowControl::Exception => {}
            _ => current = Some(holds),
        }
    }
    None
}

/// As [`argument_in`], and also through a frame slot: when the last write
/// to `register` before `body[index]` (in a straight walk back) loads it
/// from `[rbp/rsp + disp]`, and the function writes that slot only once,
/// before that load, by storing an incoming argument there, and never takes
/// its address, the register holds that argument.
pub(crate) fn argument_in_or_slot(body: &[Instruction], index: usize, register: Register) -> Option<Register> {
    if let Some(argument) = argument_in(body, index, register) {
        return Some(argument);
    }
    let loaded = last_write(body, index, register)?;
    let load = &body[loaded];
    if load.code() != Code::Mov_r64_rm64
        || load.op1_kind() != OpKind::Memory
        || !matches!(load.memory_base(), Register::RBP | Register::RSP)
        || load.memory_index() != Register::None
    {
        return None;
    }
    let slot = (load.memory_base(), load.memory_displacement64());
    let mut info = InstructionInfoFactory::new();
    let mut stored = None;
    for (at, instruction) in body.iter().enumerate() {
        if instruction.code() == Code::Lea_r64_m
            && instruction.memory_index() == Register::None
            && (instruction.memory_base(), instruction.memory_displacement64()) == slot
        {
            return None;
        }
        let writes = info.info(instruction).used_memory().iter().any(|memory| {
            is_write(memory.access())
                && memory.index() == Register::None
                && (memory.base(), memory.displacement()) == slot
        });
        if !writes {
            continue;
        }
        if stored.is_some()
            || at >= loaded
            || instruction.code() != Code::Mov_rm64_r64
            || instruction.op1_kind() != OpKind::Register
        {
            return None;
        }
        stored = Some(argument_in(body, at, instruction.op1_register())?);
    }
    stored
}

/// The fields read through the function's incoming argument `register`: the
/// displacement of each `mov reg, [copy + disp]`. Copies are
/// followed through `mov reg, reg` and through frame slots it is stored in
/// and loaded back from, in a straight walk from the entry.
pub(crate) fn argument_fields(body: &[Instruction], register: Register) -> Vec<usize> {
    let mut info = InstructionInfoFactory::new();
    let mut holders = vec![register];
    let mut slots: Vec<(Register, u64)> = Vec::new();
    let mut fields = Vec::new();
    for (index, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() == Mnemonic::Call {
            if is_stack_probe(body, index) {
                holders.retain(|held| !matches!(held, Register::R10 | Register::R11));
            } else {
                holders.retain(|held| !VOLATILE.contains(held));
            }
            continue;
        }
        let mov = instruction.mnemonic() == Mnemonic::Mov;
        let memory = (instruction.op0_kind() == OpKind::Memory
            || instruction.op1_kind() == OpKind::Memory)
            && instruction.memory_index() == Register::None;
        let base = instruction.memory_base();
        let slot = (base, instruction.memory_displacement64());
        let mut held = None;
        if mov && memory && instruction.op1_kind() == OpKind::Memory {
            if holders.contains(&base) {
                fields.push(instruction.memory_displacement64() as usize);
            } else if slots.contains(&slot) {
                held = Some(instruction.op0_register().full_register());
            }
        }
        if mov && instruction.op0_kind() == OpKind::Register && instruction.op1_kind() == OpKind::Register
            && holders.contains(&instruction.op1_register().full_register())
        {
            held = Some(instruction.op0_register().full_register());
        }
        if mov && memory && instruction.op0_kind() == OpKind::Memory {
            if instruction.op1_kind() == OpKind::Register
                && holders.contains(&instruction.op1_register().full_register())
                && matches!(base, Register::RBP | Register::RSP)
            {
                slots.push(slot);
            } else {
                slots.retain(|&known| known != slot);
            }
        }
        each_written(&mut info, instruction, |written| holders.retain(|&holder| holder != written));
        holders.extend(held);
    }
    fields
}

const VOLATILE: [Register; 7] = [
    Register::RAX,
    Register::RCX,
    Register::RDX,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
];

fn is_write(access: OpAccess) -> bool {
    matches!(
        access,
        OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite
    )
}

/// The index of the last instruction before `body[index]` that writes
/// `register`, in a straight walk back.
pub(crate) fn last_write(body: &[Instruction], index: usize, register: Register) -> Option<usize> {
    let mut info = InstructionInfoFactory::new();
    let register = register.full_register();
    (0..index.min(body.len())).rev().find(|&at| {
        let instruction = &body[at];
        // A call returns in rax and may change the other volatile registers.
        if instruction.mnemonic() == Mnemonic::Call {
            return VOLATILE.contains(&register);
        }
        writes(&mut info, instruction, register)
    })
}

/// Every instruction whose write can be what `register` holds just before
/// `body[index]`: the last write on each way there, by the function's
/// branches forwards and back. `None` where a way there begins without one:
/// at the function's entry, or at code that nothing is seen to lead to (a
/// jump table's case).
pub(crate) fn reaching_writes(body: &[Instruction], index: usize, register: Register) -> Option<Vec<usize>> {
    let register = register.full_register();
    let mut branches: HashMap<u64, Vec<usize>> = HashMap::new();
    for (at, instruction) in body.iter().enumerate() {
        if matches!(instruction.flow_control(), FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch) {
            branches.entry(instruction.near_branch_target()).or_default().push(at);
        }
    }
    let goes_on = |instruction: &Instruction| {
        !matches!(
            instruction.flow_control(),
            FlowControl::UnconditionalBranch
                | FlowControl::Return
                | FlowControl::IndirectBranch
                | FlowControl::Interrupt
                | FlowControl::Exception
        )
    };
    let mut info = InstructionInfoFactory::new();
    let mut seen = vec![false; body.len()];
    let mut open = vec![index];
    let mut found = Vec::new();
    while let Some(at) = open.pop() {
        let mut before = branches.get(&body.get(at)?.ip()).cloned().unwrap_or_default();
        before.extend(at.checked_sub(1).filter(|&previous| goes_on(&body[previous])));
        // Nothing runs the padding between a jump and what comes after it.
        if before.is_empty() && body[at].mnemonic() != Mnemonic::Nop {
            return None;
        }
        for at in before {
            if std::mem::replace(&mut seen[at], true) {
                continue;
            }
            let instruction = &body[at];
            let wrote = if instruction.mnemonic() == Mnemonic::Call {
                VOLATILE.contains(&register)
            } else {
                writes(&mut info, instruction, register)
            };
            if wrote { found.push(at) } else { open.push(at) }
        }
    }
    found.sort_unstable();
    Some(found)
}

/// Whether `instruction` writes `register`, a whole one.
fn writes(info: &mut InstructionInfoFactory, instruction: &Instruction, register: Register) -> bool {
    let mut found = false;
    each_written(info, instruction, |written| found |= written == register);
    found
}

/// The displacement of a memory operand, if it is `[base + disp]`.
pub(crate) fn displacement(instruction: &Instruction, base: Register) -> Option<usize> {
    (instruction.memory_base() == base && instruction.memory_index() == Register::None)
        .then(|| usize::try_from(instruction.memory_displacement64() as i64).ok())
        .flatten()
}

/// One step of [`field_sequence`]: an instruction with the memory operand
/// `[base + displacement]` that `is` accepts.
pub(crate) struct FieldStep {
    pub(crate) displacement: usize,
    pub(crate) is: fn(&Instruction) -> bool,
}

/// Where in `body` the `steps` happen in order through one base register,
/// each within `window` instructions of the step before and with the base
/// unchanged in between: the index of the first. Whatever the compiler
/// schedules between them, and which register is the base, do not matter.
pub(crate) fn field_sequence(body: &[Instruction], steps: &[FieldStep], window: usize) -> Option<usize> {
    let (first, rest) = steps.split_first()?;
    let mut info = InstructionInfoFactory::new();
    let step_at = |instruction: &Instruction, step: &FieldStep, base: Register| {
        displacement(instruction, base) == Some(step.displacement) && (step.is)(instruction)
    };
    (0..body.len()).find(|&start| {
        let base = body[start].memory_base();
        if !base.is_gpr64() || !step_at(&body[start], first, base) {
            return false;
        }
        let mut at = start;
        rest.iter().all(|step| {
            for next in at + 1..(at + 1 + window).min(body.len()) {
                if step_at(&body[next], step, base) {
                    at = next;
                    return true;
                }
                let writes_base = body[next].mnemonic() == Mnemonic::Call && VOLATILE.contains(&base)
                    || writes(&mut info, &body[next], base);
                if writes_base {
                    return false;
                }
            }
            false
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Over this test's own code: what the short way says is written is
    /// what the decoder's tables say.
    #[test]
    fn written_registers_are_those_of_the_decoders_tables() {
        let image = Image::main_module().unwrap();
        let mut info = InstructionInfoFactory::new();
        let mut compared = 0;
        for section in image.sections().iter().filter(|section| section.executable) {
            let code = image.read(section.address, section.len.min(8 << 20)).unwrap();
            for instruction in instructions(code, section.address) {
                let mut short = Vec::new();
                each_written(&mut info, &instruction, |register| short.push(register));
                let mut told: Vec<Register> = info
                    .info(&instruction)
                    .used_registers()
                    .iter()
                    .filter(|used| is_write(used.access()))
                    .map(|used| used.register().full_register())
                    .collect();
                short.sort_unstable();
                told.sort_unstable();
                assert_eq!(short, told, "{instruction:?}");
                compared += 1;
            }
        }
        assert!(compared > 100_000, "{compared}");
    }

    /// Over this test's own code: text is found where the decoder has the
    /// first load of it.
    #[test]
    fn a_functions_text_is_found_without_decoding_it() {
        let image = Image::main_module().unwrap();
        let mut compared = 0;
        let mut next = image.sections().iter().find(|section| section.executable).unwrap().address;
        while compared < 5_000 {
            let Some((start, end)) = image.function(next) else {
                next += 1;
                continue;
            };
            next = end;
            let loads = function_loads(&image, start).unwrap_or_default();
            for &(_, target) in &loads {
                let Some(text) = image.read(target, 12) else { continue };
                let first = loads.iter().find(|&&(_, target)| image.read(target, 12) == Some(text)).unwrap().0;
                assert_eq!(loads_text(&image, start, text), Some(first), "{start:#x}");
                compared += 1;
            }
        }
    }

    #[test]
    fn a_function_is_decoded_once_while_kept() {
        let image = Image::main_module().unwrap();
        let start = image.function(tracks_call_arguments as *const () as usize).unwrap().0;
        let apart = function(&image, start).unwrap();
        let keep = keep_decoded();
        let first = function(&image, start).unwrap();
        assert_eq!(apart, first);
        assert!(Arc::ptr_eq(&first, &function(&image, start).unwrap()));
        drop(keep);
        assert!(!Arc::ptr_eq(&first, &function(&image, start).unwrap()));
    }

    #[test]
    fn tracks_call_arguments() {
        // lea rdx,[rip+0x10]; lea rcx,[rbp+0x540]; push 0xb; pop r8; call +0;
        // lea rcx,[rbp+0x260]; call +0
        let code = [
            0x48, 0x8d, 0x15, 0x10, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x8d, 0x40, 0x05, 0x00, 0x00,
            0x6a, 0x0b, 0x41, 0x58, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x8d, 0x60, 0x02,
            0x00, 0x00, 0xe8, 0x00, 0x00, 0x00, 0x00,
        ];
        let body: Vec<_> = instructions(&code, 0x1000).collect();
        let found = calls(&body);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].args[0], Value::Frame(Register::RBP, 0x540));
        assert_eq!(found[0].args[1], Value::Static(0x1017));
        assert_eq!(found[0].args[2], Value::Immediate(0xb));
        assert_eq!(found[1].args[0], Value::Frame(Register::RBP, 0x260));
        assert_eq!(found[1].args[1], Value::Unknown);
    }

    #[test]
    fn follows_an_argument_through_the_frame() {
        // mov [rbp+0x10],rdx; call +0; mov rax,[rdx+0x20]; mov rcx,[rbp+0x10];
        // mov rax,[rcx+0x7c0]
        let code = [
            0x48, 0x89, 0x55, 0x10, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x42, 0x20, 0x48,
            0x8b, 0x4d, 0x10, 0x48, 0x8b, 0x81, 0xc0, 0x07, 0x00, 0x00,
        ];
        let body: Vec<_> = instructions(&code, 0x1000).collect();
        // The call ends rdx; the copy kept in the frame outlives it.
        assert_eq!(argument_fields(&body, Register::RDX), [0x7c0]);
        assert_eq!(last_write(&body, 4, Register::RCX), Some(3));
        assert_eq!(last_write(&body, 2, Register::RAX), Some(1));
        assert_eq!(last_write(&body, 2, Register::RBX), None);
    }

    /// As the settings page renderer reads its page since 2.0.102306: after
    /// the branch that shows a notice instead, which reuses the register.
    #[test]
    fn a_write_on_another_way_does_not_reach() {
        // mov r14,rcx; test eax,eax; je read; mov r14,rdx; jmp end; nop;
        // read: movzx eax,byte [r14+0x28]; end: ret
        let code = [
            0x49, 0x89, 0xce, 0x85, 0xc0, 0x74, 0x06, 0x49, 0x89, 0xd6, 0xeb, 0x06, 0x90, 0x41, 0x0f, 0xb6, 0x46, 0x28,
            0xc3,
        ];
        let body: Vec<_> = instructions(&code, 0x1000).collect();
        assert_eq!(body.len(), 8);
        assert_eq!(last_write(&body, 6, Register::R14), Some(3));
        assert_eq!(reaching_writes(&body, 6, Register::R14), Some(vec![0]));
        // Both reach the end, and nothing writes rbx on the way.
        assert_eq!(reaching_writes(&body, 7, Register::R14), Some(vec![0, 3]));
        assert_eq!(reaching_writes(&body, 6, Register::RBX), None);
    }

    /// As the method that reads a type's value into its slot does since
    /// 2.0.102217, dropping what the slot has before copying the value in.
    #[test]
    fn an_argument_kept_in_one_frame_slot_is_still_the_argument() {
        // mov r15,rcx; call +0; mov [rbp+0x910],r15; mov rcx,[rbp+0x910];
        // call +0; mov r8d,0x4b8; mov rcx,[rbp+0x910]; call +0
        let code = [
            0x49, 0x89, 0xcf, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xbd, 0x10, 0x09, 0x00,
            0x00, 0x48, 0x8b, 0x8d, 0x10, 0x09, 0x00, 0x00, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x41,
            0xb8, 0xb8, 0x04, 0x00, 0x00, 0x48, 0x8b, 0x8d, 0x10, 0x09, 0x00, 0x00, 0xe8, 0x00,
            0x00, 0x00, 0x00,
        ];
        let rcx = |code: &[u8]| {
            let body: Vec<_> = instructions(code, 0x1000).collect();
            assert_eq!(body.len(), 8);
            assert_eq!(argument_in(&body, 7, Register::RCX), None);
            argument_in_or_slot(&body, 7, Register::RCX)
        };
        assert_eq!(rcx(&code), Some(Register::RCX));
        // In place of the first load, `mov [rbp+0x910],rax` stores something
        // else there, and with `lea rcx,[rbp+0x910]` the call may.
        for other in [[0x48, 0x89, 0x85], [0x48, 0x8d, 0x8d]] {
            let mut code = code;
            code[15..18].copy_from_slice(&other);
            assert_eq!(rcx(&code), None);
        }
    }
}
