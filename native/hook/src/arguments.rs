//! How many arguments a function of the Phoenix image takes.
//!
//! A detour is entered in the place of its target and calls on with the
//! arguments it declares. An argument the target takes beyond those is not
//! passed on: the target reads whatever the detour left in that register or
//! stack slot, a value that differs from call to call. Phoenix 2.0.100863
//! gave its REST request builder a fifth argument, whether to leave out
//! the client's own headers; the host's four-argument detour then built a
//! request now and then without the account's authorization, and Discord
//! answered it 401.
//!
//! So the count is read from the target's code and a hook is refused when
//! its detour passes on fewer ([`crate::hook`]). Only the Windows x64
//! calling convention is read; elsewhere nothing is known, and nothing is
//! refused.

use crate::{Arch, Format, Image};
use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};

/// The arguments passed in registers: RCX, RDX, R8 and R9.
const IN_REGISTERS: [Register; 4] = [Register::RCX, Register::RDX, Register::R8, Register::R9];
/// Where the fifth argument is, from the stack pointer at entry: past the
/// return address and the four slots the callee may use as it likes.
const FIRST_ON_STACK: i64 = 0x28;
/// More arguments than any function of Phoenix takes: a read further up is
/// of the caller's frame by some other rule, and no argument.
const MOST: usize = 24;

/// How many arguments the function starting at `function` reads: the
/// highest it reads from a register before its first call, or from the
/// stack anywhere. `None` where that cannot be told.
pub fn arguments(image: &Image, function: usize) -> Option<usize> {
    if image.arch() != Arch::X86_64 || image.format() != Format::Pe {
        return None;
    }
    let code = image.function_code(function)?;
    let frame = Frame::read(image, function)?;
    Some(count(code, function, frame))
}

/// What a function's prologue does to the stack, from its unwind data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Frame {
    /// How far below its value at entry the stack pointer is once the
    /// prologue has run.
    size: i64,
    /// How long the prologue is: within it the stack pointer still moves.
    prologue: usize,
    /// The frame register, and where it points from the stack pointer at
    /// entry.
    pointer: Option<(Register, i64)>,
}

impl Frame {
    fn read(image: &Image, function: usize) -> Option<Self> {
        let info = image.unwind(function)?;
        let head = image.read(info, 4)?;
        let (version, flags) = (head[0] & 7, head[0] >> 3);
        // A chained entry describes a part of some other function.
        if version != 1 || flags & 4 != 0 {
            return None;
        }
        let codes = image.read(info + 4, usize::from(head[2]) * 2)?;
        Self::parse(head[1], head[3], codes)
    }

    /// `codes` are the unwind codes, last prologue instruction first.
    fn parse(prologue: u8, frame_register: u8, codes: &[u8]) -> Option<Self> {
        let word = |slot: usize| Some(i64::from(u16::from_le_bytes([*codes.get(slot * 2)?, *codes.get(slot * 2 + 1)?])));
        let mut size = 0;
        // What is taken off the stack before the frame register is set.
        let mut before_pointer = None;
        let mut slot = 0;
        while slot * 2 < codes.len() {
            let (operation, info) = (codes[slot * 2 + 1] & 0xf, i64::from(codes[slot * 2 + 1] >> 4));
            let (slots, taken) = match operation {
                // UWOP_PUSH_NONVOL
                0 => (1, 8),
                // UWOP_ALLOC_LARGE: the size in eight-byte units in one
                // slot, or in bytes in two.
                1 if info == 0 => (2, word(slot + 1)? * 8),
                1 => (3, word(slot + 1)? | word(slot + 2)? << 16),
                // UWOP_ALLOC_SMALL
                2 => (1, info * 8 + 8),
                // UWOP_SET_FPREG: everything listed after it ran before it.
                3 => {
                    before_pointer = Some(size);
                    (1, 0)
                }
                // UWOP_SAVE_NONVOL, UWOP_SAVE_XMM128, and their far forms.
                4 | 8 => (2, 0),
                5 | 9 => (3, 0),
                // A machine frame, or a code of a later version.
                _ => return None,
            };
            size += taken;
            slot += slots;
        }
        let pointer = match (frame_register & 0xf, before_pointer) {
            (0, _) => None,
            (number, Some(after)) => {
                let register = [
                    Register::RAX, Register::RCX, Register::RDX, Register::RBX, Register::RSP, Register::RBP, Register::RSI, Register::RDI,
                    Register::R8, Register::R9, Register::R10, Register::R11, Register::R12, Register::R13, Register::R14, Register::R15,
                ][usize::from(number)];
                // Set to the stack pointer of that moment, plus the offset.
                Some((register, i64::from(frame_register >> 4) * 16 - (size - after)))
            }
            (_, None) => return None,
        };
        Some(Self { size, prologue: usize::from(prologue), pointer })
    }
}

/// The count for `code`, the whole of a function at `address`.
fn count(code: &[u8], address: usize, frame: Frame) -> usize {
    let mut decoder = Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE);
    let mut facts = InstructionInfoFactory::new();
    let mut instruction = Instruction::default();
    let mut most = 0;
    // Registers hold arguments until the first call, branch or return: a
    // read of one not yet written, on the way there, is of an argument.
    let mut registers = true;
    let mut written = [false; IN_REGISTERS.len()];
    // An argument's stack slot is the callee's to reuse once it is read.
    let mut rewritten = [false; MOST + 1];
    while decoder.can_decode() {
        decoder.decode_out(&mut instruction);
        if instruction.is_invalid() {
            break;
        }
        let at = instruction.ip() as usize - address;
        let info = facts.info(&instruction);
        if registers {
            // `xor r8d, r8d` reads nothing.
            let clears = matches!(instruction.mnemonic(), Mnemonic::Xor | Mnemonic::Sub)
                && instruction.op0_kind() == OpKind::Register
                && instruction.op1_kind() == OpKind::Register
                && instruction.op0_register() == instruction.op1_register();
            // Nor does putting a register in the slot kept for it.
            let homed = instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSP
                && at < frame.prologue.max(1);
            for used in info.used_registers() {
                let Some(index) = IN_REGISTERS.iter().position(|&register| register == used.register().full_register()) else {
                    continue;
                };
                let reads = matches!(used.access(), OpAccess::Read | OpAccess::ReadWrite | OpAccess::CondRead | OpAccess::ReadCondWrite);
                if reads && !written[index] && !clears && !homed {
                    most = most.max(index + 1);
                }
                if matches!(used.access(), OpAccess::Write | OpAccess::ReadWrite) {
                    written[index] = true;
                }
            }
            registers = instruction.flow_control() == FlowControl::Next;
        }
        if at < frame.prologue {
            continue;
        }
        for memory in info.used_memory() {
            if memory.index() != Register::None {
                continue;
            }
            let from_entry = if memory.base() == Register::RSP {
                memory.displacement() as i64 - frame.size
            } else if let Some((register, offset)) = frame.pointer
                && memory.base() == register
            {
                memory.displacement() as i64 + offset
            } else {
                continue;
            };
            if from_entry < FIRST_ON_STACK {
                continue;
            }
            // `lea` reads nothing, but takes the address of what is there.
            let size = (memory.memory_size().size() as i64).max(1);
            let (first, last) = ((from_entry / 8) as usize, ((from_entry + size - 1) / 8) as usize);
            if last > MOST {
                continue;
            }
            if memory.access() == OpAccess::Write {
                rewritten[first..=last].fill(true);
            } else if let Some(read) = (first..=last).rev().find(|&slot| !rewritten[slot]) {
                most = most.max(read);
            }
        }
    }
    most
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(size: i64, pointer: Option<(Register, i64)>, prologue: usize) -> Frame {
        Frame { size, prologue, pointer }
    }

    #[test]
    fn a_frame_is_what_the_unwind_codes_take_off_the_stack() {
        // push rbp; push rsi; sub rsp, 0x1b8; lea rbp, [rsp + 0x80], listed
        // last first.
        let codes = [0x13, 0x83, 0x0b, 0x01, 0x37, 0x00, 0x02, 0x60, 0x01, 0x50];
        assert_eq!(Frame::parse(0x13, 0x85, &codes), Some(frame(0x1c8, Some((Register::RBP, 0x80 - 0x1c8)), 0x13)));
        // sub rsp, 0x28 alone.
        assert_eq!(Frame::parse(4, 0, &[0x04, 0x42]), Some(frame(0x28, None, 4)));
        // A large allocation in bytes.
        assert_eq!(Frame::parse(7, 0, &[0x07, 0x11, 0x00, 0x00, 0x10, 0x00]), Some(frame(0x10_0000, None, 7)));
        // A machine frame is not read.
        assert_eq!(Frame::parse(0, 0, &[0x00, 0x0a]), None);
    }

    #[test]
    fn a_fifth_argument_is_one_read_from_the_stack() {
        // sub rsp, 0x28; mov al, [rsp + 0x50]; add rsp, 0x28; ret
        let code = [0x48, 0x83, 0xec, 0x28, 0x8a, 0x44, 0x24, 0x50, 0x48, 0x83, 0xc4, 0x28, 0xc3];
        assert_eq!(count(&code, 0x1000, frame(0x28, None, 4)), 5);
        // Through a frame register: push rbp; sub rsp, 0x40;
        // lea rbp, [rsp + 0x20]; mov rax, [rbp + 0x58]
        let code = [0x55, 0x48, 0x83, 0xec, 0x40, 0x48, 0x8d, 0x6c, 0x24, 0x20, 0x48, 0x8b, 0x45, 0x58, 0xc3];
        assert_eq!(count(&code, 0x1000, frame(0x48, Some((Register::RBP, 0x20 - 0x48)), 10)), 6);
    }

    #[test]
    fn the_callers_slots_and_the_functions_own_are_no_arguments() {
        // sub rsp, 0x38; mov [rsp + 0x20], rcx (an argument of a call it
        // makes); mov rax, [rsp + 0x58] (a slot it may use as it likes); ret
        let code = [0x48, 0x83, 0xec, 0x38, 0x48, 0x89, 0x4c, 0x24, 0x20, 0x48, 0x8b, 0x44, 0x24, 0x58, 0xc3];
        assert_eq!(count(&code, 0x1000, frame(0x38, None, 4)), 1);
    }

    #[test]
    fn register_arguments_are_those_read_before_they_are_written() {
        // mov rax, r8; xor r9d, r9d; mov rdx, rax; ret: three, since R9 is
        // only cleared and RDX only written.
        let code = [0x4c, 0x89, 0xc0, 0x45, 0x31, 0xc9, 0x48, 0x89, 0xc2, 0xc3];
        assert_eq!(count(&code, 0x1000, frame(0, None, 0)), 3);
        // After a call the registers are whatever the callee left:
        // call +0; mov rax, r9; ret
        let code = [0xe8, 0x00, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xc8, 0xc3];
        assert_eq!(count(&code, 0x1000, frame(0, None, 0)), 0);
    }

    #[test]
    fn a_slot_written_first_is_not_an_argument() {
        // sub rsp, 0x28; mov [rsp + 0x50], rax; mov rcx, [rsp + 0x50]; ret
        let code = [0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0x44, 0x24, 0x50, 0x48, 0x8b, 0x4c, 0x24, 0x50, 0xc3];
        assert_eq!(count(&code, 0x1000, frame(0x28, None, 4)), 0);
    }
}
