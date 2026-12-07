//! Inline function hooks.
//!
//! The first whole instructions of the target, at least [`JUMP`] bytes, are
//! moved to a trampoline that then jumps back past them. The target's entry
//! is overwritten with an absolute jump to the detour. Only instructions
//! that run the same from any address are moved: no branches, calls, returns
//! or RIP-relative operands.

use crate::image::Image;
use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, OpKind};
use std::{
    ffi::c_void,
    sync::{Mutex, PoisonError},
};
use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
        VirtualAlloc, VirtualProtect,
    },
    Threading::GetCurrentProcess,
};

/// `jmp qword [rip+0]` followed by the 8-byte target.
const JUMP: usize = 14;
/// Room for each trampoline: moved instructions plus a jump back.
const SLOT: usize = 64;
const PAGE: usize = 4096;

fn absolute_jump(target: usize) -> [u8; JUMP] {
    let mut jump = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    jump[6..].copy_from_slice(&target.to_le_bytes());
    jump
}

/// The length of the whole instructions at `address` covering a jump, or why
/// they cannot be moved.
fn movable_prefix(code: &[u8], address: usize, jump_len: usize) -> Result<usize, String> {
    let mut decoder = Decoder::with_ip(64, code, address as u64, DecoderOptions::NONE);
    let mut instruction = Instruction::default();
    let mut length = 0;
    while length < jump_len {
        if !decoder.can_decode() {
            return Err("the hooked function is too short".into());
        }
        decoder.decode_out(&mut instruction);
        if instruction.is_invalid() {
            return Err(format!(
                "undecodable instruction at {:#x}",
                instruction.ip()
            ));
        }
        if instruction.flow_control() != FlowControl::Next || instruction.is_ip_rel_memory_operand()
        {
            return Err(format!(
                "instruction at {:#x} cannot be moved to a trampoline",
                instruction.ip()
            ));
        }
        length += instruction.len();
    }
    Ok(length)
}

/// Trampolines are carved from read-write pages that become read-execute
/// once filled, so no page is ever writable and executable at once.
struct Arena {
    page: usize,
    used: usize,
    /// Number of active [`HookBatch`] scopes deferring the final RX protect.
    batch_depth: usize,
    /// Whether the current page is currently `PAGE_READWRITE`.
    writable: bool,
}

static ARENA: Mutex<Arena> = Mutex::new(Arena {
    page: 0,
    used: PAGE,
    batch_depth: 0,
    writable: false,
});

/// Keeps trampoline arena pages writable until dropped, avoiding repeated
/// `VirtualProtect` and `FlushInstructionCache` transitions when installing
/// many hooks before Phoenix's entry point.
pub struct HookBatch(());

/// Defers `PAGE_EXECUTE_READ` protection of newly filled trampoline pages until
/// the returned guard is dropped.
///
/// # Safety
/// No thread may execute any trampoline until the returned [`HookBatch`] is
/// dropped.
pub unsafe fn begin_batch() -> HookBatch {
    let mut arena = ARENA.lock().unwrap_or_else(PoisonError::into_inner);
    arena.batch_depth += 1;
    HookBatch(())
}

impl Drop for HookBatch {
    fn drop(&mut self) {
        let mut arena = ARENA.lock().unwrap_or_else(PoisonError::into_inner);
        arena.batch_depth = arena.batch_depth.saturating_sub(1);
        if arena.batch_depth == 0 && arena.writable && arena.page != 0 {
            let mut previous: PAGE_PROTECTION_FLAGS = 0;
            // SAFETY: the arena owns this page and no trampoline has run yet.
            unsafe {
                if VirtualProtect(
                    arena.page as *const c_void,
                    PAGE,
                    PAGE_EXECUTE_READ,
                    &mut previous,
                ) == 0
                {
                    arena.used = PAGE;
                } else {
                    FlushInstructionCache(GetCurrentProcess(), arena.page as *const c_void, arena.used);
                }
            }
            arena.writable = false;
        }
    }
}

/// # Safety
/// `bytes` must be valid code that only jumps to valid code.
unsafe fn place_trampoline(bytes: &[u8]) -> Result<usize, String> {
    assert!(bytes.len() <= SLOT);
    let mut arena = ARENA.lock().unwrap_or_else(PoisonError::into_inner);
    let mut previous: PAGE_PROTECTION_FLAGS = 0;
    // SAFETY: the arena owns these pages. A page is made writable only while
    // no trampoline on it can run: hooks are installed before Phoenix's main
    // thread starts, and each trampoline is written once.
    unsafe {
        if arena.used + SLOT > PAGE {
            // Finalize the previous full page if it was kept writable in a batch.
            if arena.writable && arena.page != 0 {
                if VirtualProtect(
                    arena.page as *const c_void,
                    PAGE,
                    PAGE_EXECUTE_READ,
                    &mut previous,
                ) != 0
                {
                    FlushInstructionCache(GetCurrentProcess(), arena.page as *const c_void, arena.used);
                }
                arena.writable = false;
            }
            let page = VirtualAlloc(
                std::ptr::null(),
                PAGE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if page.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            arena.page = page as usize;
            arena.used = 0;
            arena.writable = true;
        } else if !arena.writable {
            if VirtualProtect(
                arena.page as *const c_void,
                PAGE,
                PAGE_READWRITE,
                &mut previous,
            ) == 0
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
            arena.writable = true;
        }
        let slot = arena.page + arena.used;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), slot as *mut u8, bytes.len());
        arena.used += SLOT;
        if arena.batch_depth == 0 {
            if VirtualProtect(
                arena.page as *const c_void,
                PAGE,
                PAGE_EXECUTE_READ,
                &mut previous,
            ) == 0
            {
                // Earlier trampolines on this page may now be unusable, so never
                // reuse it.
                arena.used = PAGE;
                arena.writable = false;
                return Err(std::io::Error::last_os_error().to_string());
            }
            arena.writable = false;
            FlushInstructionCache(GetCurrentProcess(), slot as *const c_void, bytes.len());
        }
        Ok(slot)
    }
}

/// Whether any direct branch in `code`, the whole function at `start`,
/// lands inside its first `moved` bytes, which a hook replaces.
fn branches_into(code: &[u8], start: usize, moved: usize) -> bool {
    let mut decoder = Decoder::with_ip(64, code, start as u64, DecoderOptions::NONE);
    let mut instruction = Instruction::default();
    while decoder.can_decode() {
        decoder.decode_out(&mut instruction);
        if matches!(
            instruction.op0_kind(),
            OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
        ) {
            let target = instruction.near_branch_target() as usize;
            if target > start && target < start + moved {
                return true;
            }
        }
    }
    false
}

/// Redirects the function at `function` to `detour` and returns a pointer
/// that calls the original.
///
/// # Safety
/// No thread may run `function`, or any function hooked earlier, while this
/// runs: trampoline pages are briefly made writable. `detour` must have the
/// function's exact ABI.
pub unsafe fn hook(image: &Image, function: usize, detour: usize) -> Result<usize, String> {
    // SAFETY: this forwards the pre-entry and ABI requirements of `hook`.
    unsafe { hook_entry(image, function, &absolute_jump(detour)) }
}

/// Installs a shorter entry jump for a checked Win64 function with no input
/// in RAX. The trampoline's jump back preserves the original register state.
///
/// # Safety
/// The requirements of [`hook`] apply, and the original entry must allow RAX
/// to be clobbered before its first instruction.
pub unsafe fn hook_with_scratch_rax(image: &Image, function: usize, detour: usize) -> Result<usize, String> {
    let mut jump = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xe0];
    jump[2..10].copy_from_slice(&detour.to_le_bytes());
    // SAFETY: caller checked the entry ABI and guaranteed exclusive access.
    unsafe { hook_entry(image, function, &jump) }
}

unsafe fn hook_entry(image: &Image, function: usize, jump: &[u8]) -> Result<usize, String> {
    let code = image
        .function_code(function)
        .ok_or_else(|| format!("{function:#x} is not a mapped function entry"))?;
    let moved = movable_prefix(&code[..code.len().min(SLOT - JUMP)], function, jump.len())?;
    if branches_into(code, function, moved) {
        return Err(format!(
            "{function:#x} branches back into its first {moved} bytes"
        ));
    }
    let mut trampoline = code[..moved].to_vec();
    trampoline.extend_from_slice(&absolute_jump(function + moved));
    // SAFETY: the moved instructions are position independent, and the
    // trampoline continues at the next original instruction.
    let original = unsafe { place_trampoline(&trampoline)? };
    let mut entry = jump.to_vec();
    entry.resize(moved, 0xcc);
    // SAFETY: the caller guarantees no thread runs the entry while it changes.
    unsafe { image.patch(function, &entry)? };
    Ok(original)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_whole_prologue_instructions() {
        // push rbp; push r15; push r14; push r13; push r12; push rsi; push rdi;
        // push rbx; sub rsp, 0x8f8
        let code = [
            0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x81,
            0xec, 0xf8, 0x08, 0x00, 0x00, 0x90,
        ];
        assert_eq!(movable_prefix(&code, 0x1000, JUMP), Ok(19));
    }

    #[test]
    fn refuses_rip_relative_and_branches() {
        // lea rax, [rip+0]; then padding.
        let lea = [
            0x48, 0x8d, 0x05, 0, 0, 0, 0, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
        ];
        assert!(movable_prefix(&lea, 0x1000, JUMP).is_err());
        // jmp +0 within the first 14 bytes.
        let jump = [
            0x90, 0xeb, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
        ];
        assert!(movable_prefix(&jump, 0x1000, JUMP).is_err());
    }

    #[test]
    fn finds_loops_back_into_the_prologue() {
        // nop x4; jmp -6 (to offset 0x1000 + 2)
        let code = [0x90, 0x90, 0x90, 0x90, 0xeb, 0xfc];
        assert!(branches_into(&code, 0x1000, 4));
        assert!(!branches_into(&code, 0x1000, 2));
    }

    #[test]
    fn encodes_absolute_jumps() {
        let jump = absolute_jump(0x1122_3344_5566_7788);
        assert_eq!(&jump[..6], &[0xff, 0x25, 0, 0, 0, 0]);
        assert_eq!(&jump[6..], &0x1122_3344_5566_7788usize.to_le_bytes());
    }
}
