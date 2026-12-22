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
        MEM_COMMIT, MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS,
        PAGE_READWRITE, VirtualAlloc, VirtualProtect, VirtualQuery,
    },
    Threading::GetCurrentProcess,
};

/// `jmp qword [rip+0]` followed by the 8-byte target.
const JUMP: usize = 14;
/// Room for each trampoline: moved instructions plus a jump back.
const SLOT: usize = 64;
const PAGE: usize = 4096;
/// `jmp rel32`: the entry jump of [`hook_near`].
const NEAR_JUMP: usize = 5;
/// How far from the code it serves a relay may be, within what a `rel32`
/// reaches.
const REACH: usize = 0x7ff0_0000;
/// Windows places allocations on 64 KB boundaries.
const GRANULARITY: usize = 0x1_0000;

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

/// One write [`Image::patch`] made inside a [`transaction`].
struct Written {
    address: usize,
    original: Vec<u8>,
    new: Vec<u8>,
    executable: bool,
}

/// What the install a [`transaction`] runs has changed so far.
#[derive(Default)]
struct Journal {
    written: Vec<Written>,
    detours: Vec<usize>,
}

thread_local! {
    /// The journals of the transactions running on this thread, innermost
    /// last.
    static JOURNALS: std::cell::RefCell<Vec<Journal>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Notes a write [`Image::patch`] made, for the transaction running, if any.
pub(crate) fn record_write(address: usize, original: Vec<u8>, new: &[u8], executable: bool) {
    JOURNALS.with(|journals| {
        if let Some(journal) = journals.borrow_mut().last_mut() {
            journal.written.push(Written { address, original, new: new.to_vec(), executable });
        }
    });
}

fn record_detour(address: usize) {
    JOURNALS.with(|journals| {
        if let Some(journal) = journals.borrow_mut().last_mut() {
            journal.detours.push(address);
        }
    });
}

/// What an install changed in Phoenix.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    /// Every address it wrote over.
    pub written: Vec<usize>,
    /// Every function it sends Phoenix to: the detours it hooked in, and
    /// any pointer it wrote.
    pub detours: Vec<usize>,
}

/// Runs `install` so that it changes Phoenix wholly or not at all: if it
/// fails or panics, every byte it wrote over Phoenix is put back, newest
/// first, and nothing it hooked can run. A feature that hooks two functions
/// and fails on the second must not leave the first routed to a detour
/// that was never given its original.
///
/// Returns what `install` returned, and, when it succeeded, what it
/// changed. A transaction inside another becomes part of it.
///
/// # Safety
/// No thread may run any code `install` patches until this returns, as for
/// [`Image::patch`].
pub unsafe fn transaction<T>(install: impl FnOnce() -> Result<T, String>) -> (Result<T, String>, Footprint) {
    JOURNALS.with(|journals| journals.borrow_mut().push(Journal::default()));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(install))
        .unwrap_or_else(|_| Err("installing it panicked".to_owned()));
    let journal = JOURNALS.with(|journals| journals.borrow_mut().pop()).unwrap_or_default();
    if result.is_err() {
        for written in journal.written.iter().rev() {
            // SAFETY: the caller's guarantee; these are the bytes `patch`
            // found there, put back over the same mapped range.
            let restored = unsafe { crate::image::write_over(written.address, &written.original, written.executable) };
            debug_assert!(restored.is_ok(), "{:#x}: {restored:?}", written.address);
        }
        return (result, Footprint::default());
    }
    let pointers = journal
        .written
        .iter()
        .filter_map(|written| Some(usize::from_le_bytes(written.new.as_slice().try_into().ok()?)));
    let footprint = Footprint {
        written: journal.written.iter().map(|written| written.address).collect(),
        detours: journal.detours.iter().copied().chain(pointers).collect(),
    };
    JOURNALS.with(|journals| {
        if let Some(outer) = journals.borrow_mut().last_mut() {
            outer.written.extend(journal.written);
            outer.detours.extend(journal.detours);
        }
    });
    (result, footprint)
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

/// Pages of relays, each with how much of it is used: absolute jumps placed
/// within a `rel32` of the code that jumps to them.
static RELAYS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// What Windows says of the memory at `at`: where that stretch of it
/// starts, how long it is, and whether it is free. `None` past the end of
/// the address space.
fn region(at: usize) -> Option<(usize, usize, bool)> {
    // SAFETY: plain data, for which all zeroes is a value.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: only describes the address space.
    let known = unsafe { VirtualQuery(at as *const c_void, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
    known.then(|| (info.BaseAddress as usize, info.RegionSize, info.State == MEM_FREE))
}

/// `size` bytes of fresh read-write memory exactly at `at`, if it is free.
fn allocate_at(at: usize, size: usize) -> Option<usize> {
    // SAFETY: asks for fresh pages at a free address; fails otherwise.
    let memory = unsafe { VirtualAlloc(at as *const c_void, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    (!memory.is_null()).then_some(memory as usize)
}

/// `size` bytes of fresh read-write memory, the first free from `from` up
/// that end by `limit`. It walks from one stretch of memory to the next,
/// where trying each address in turn is thousands of calls.
pub fn allocate_above(from: usize, size: usize, limit: usize) -> Option<usize> {
    let mut at = from.next_multiple_of(GRANULARITY);
    while at.checked_add(size)? <= limit {
        let (base, length, free) = region(at)?;
        let end = base + length;
        if free && at + size <= end && let Some(memory) = allocate_at(at, size) {
            return Some(memory);
        }
        at = end.max(at + 1).next_multiple_of(GRANULARITY);
    }
    None
}

/// A free page within [`REACH`] of `near`, reserved and committed
/// read-write: the first free region above it, else below.
fn allocate_near(near: usize) -> Result<usize, String> {
    if let Some(page) = allocate_above(near, PAGE, near.saturating_add(REACH)) {
        return Ok(page);
    }
    let mut at = near & !(GRANULARITY - 1);
    while let Some(below) = at.checked_sub(GRANULARITY).filter(|&below| near - below < REACH) {
        let Some((base, _, free)) = region(below) else { break };
        if free && let Some(page) = allocate_at(below, PAGE) {
            return Ok(page);
        }
        // Whatever holds this address holds all of it down to its start.
        at = if free { below } else { base.next_multiple_of(GRANULARITY).min(below) };
    }
    Err(format!("no memory is free within reach of {near:#x}"))
}

/// Places an absolute jump to `target` within a `rel32` of `near`.
///
/// # Safety
/// `target` must be valid code.
unsafe fn place_relay(near: usize, target: usize) -> Result<usize, String> {
    let bytes = absolute_jump(target);
    let mut relays = RELAYS.lock().unwrap_or_else(PoisonError::into_inner);
    let index = match relays.iter().position(|&(page, used)| used + JUMP <= PAGE && page.abs_diff(near) < REACH) {
        Some(index) => index,
        None => {
            relays.push((allocate_near(near)?, 0));
            relays.len() - 1
        }
    };
    let (page, used) = relays[index];
    let slot = page + used;
    let mut previous: PAGE_PROTECTION_FLAGS = 0;
    // SAFETY: the page is the relays'; a relay is written once, before the
    // entry jumping to it is.
    unsafe {
        if used != 0 && VirtualProtect(page as *const c_void, PAGE, PAGE_READWRITE, &mut previous) == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), slot as *mut u8, JUMP);
        if VirtualProtect(page as *const c_void, PAGE, PAGE_EXECUTE_READ, &mut previous) == 0 {
            relays[index].1 = PAGE;
            return Err(std::io::Error::last_os_error().to_string());
        }
        FlushInstructionCache(GetCurrentProcess(), slot as *const c_void, JUMP);
    }
    relays[index].1 += JUMP;
    Ok(slot)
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

/// What a function is redirected to, and how many arguments it takes and
/// passes on to the original.
///
/// [`detour!`](crate::detour) makes one of a function and its count, which
/// the compiler checks. An address alone is a detour that passes on
/// whatever it is given: an entry written in assembly, or one that never
/// calls the original.
#[derive(Clone, Copy, Debug)]
pub struct Detour {
    address: usize,
    arguments: Option<usize>,
}

impl Detour {
    pub fn of<F: Function>(function: F) -> Self {
        Self { address: function.address(), arguments: Some(F::ARGUMENTS) }
    }
}

impl Detour {
    /// Refuses a detour that passes on fewer arguments than `function`
    /// reads.
    fn passes_on_all(self, image: &Image, function: usize) -> Result<(), String> {
        // Without a declared count there is nothing to hold it to.
        let Some(passes) = self.arguments else { return Ok(()) };
        match crate::arguments::arguments(image, function) {
            Some(takes) if takes > passes => Err(format!(
                "the function at {:#x} takes {takes} arguments and its hook passes on {passes}",
                function.wrapping_sub(image.base())
            )),
            _ => Ok(()),
        }
    }
}

impl From<usize> for Detour {
    fn from(address: usize) -> Self {
        Self { address, arguments: None }
    }
}

/// A function pointer whose type says how many arguments it takes.
pub trait Function: Copy {
    const ARGUMENTS: usize;

    fn address(self) -> usize;
}

impl<Returns> Function for unsafe extern "C" fn() -> Returns {
    const ARGUMENTS: usize = 0;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns> Function for unsafe extern "C-unwind" fn() -> Returns {
    const ARGUMENTS: usize = 0;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A> Function for unsafe extern "C" fn(A) -> Returns {
    const ARGUMENTS: usize = 1;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A> Function for unsafe extern "C-unwind" fn(A) -> Returns {
    const ARGUMENTS: usize = 1;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B> Function for unsafe extern "C" fn(A, B) -> Returns {
    const ARGUMENTS: usize = 2;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B> Function for unsafe extern "C-unwind" fn(A, B) -> Returns {
    const ARGUMENTS: usize = 2;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C> Function for unsafe extern "C" fn(A, B, C) -> Returns {
    const ARGUMENTS: usize = 3;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C> Function for unsafe extern "C-unwind" fn(A, B, C) -> Returns {
    const ARGUMENTS: usize = 3;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D> Function for unsafe extern "C" fn(A, B, C, D) -> Returns {
    const ARGUMENTS: usize = 4;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D> Function for unsafe extern "C-unwind" fn(A, B, C, D) -> Returns {
    const ARGUMENTS: usize = 4;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E> Function for unsafe extern "C" fn(A, B, C, D, E) -> Returns {
    const ARGUMENTS: usize = 5;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E> Function for unsafe extern "C-unwind" fn(A, B, C, D, E) -> Returns {
    const ARGUMENTS: usize = 5;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F> Function for unsafe extern "C" fn(A, B, C, D, E, F) -> Returns {
    const ARGUMENTS: usize = 6;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F) -> Returns {
    const ARGUMENTS: usize = 6;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G> Function for unsafe extern "C" fn(A, B, C, D, E, F, G) -> Returns {
    const ARGUMENTS: usize = 7;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G) -> Returns {
    const ARGUMENTS: usize = 7;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H> Function for unsafe extern "C" fn(A, B, C, D, E, F, G, H) -> Returns {
    const ARGUMENTS: usize = 8;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G, H) -> Returns {
    const ARGUMENTS: usize = 8;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I> Function for unsafe extern "C" fn(A, B, C, D, E, F, G, H, I) -> Returns {
    const ARGUMENTS: usize = 9;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G, H, I) -> Returns {
    const ARGUMENTS: usize = 9;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J> Function for unsafe extern "C" fn(A, B, C, D, E, F, G, H, I, J) -> Returns {
    const ARGUMENTS: usize = 10;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G, H, I, J) -> Returns {
    const ARGUMENTS: usize = 10;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K> Function for unsafe extern "C" fn(A, B, C, D, E, F, G, H, I, J, K) -> Returns {
    const ARGUMENTS: usize = 11;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G, H, I, J, K) -> Returns {
    const ARGUMENTS: usize = 11;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L> Function for unsafe extern "C" fn(A, B, C, D, E, F, G, H, I, J, K, L) -> Returns {
    const ARGUMENTS: usize = 12;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G, H, I, J, K, L) -> Returns {
    const ARGUMENTS: usize = 12;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L, M> Function for unsafe extern "C" fn(A, B, C, D, E, F, G, H, I, J, K, L, M) -> Returns {
    const ARGUMENTS: usize = 13;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L, M> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G, H, I, J, K, L, M) -> Returns {
    const ARGUMENTS: usize = 13;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L, M, N> Function for unsafe extern "C" fn(A, B, C, D, E, F, G, H, I, J, K, L, M, N) -> Returns {
    const ARGUMENTS: usize = 14;

    fn address(self) -> usize {
        self as usize
    }
}

impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L, M, N> Function for unsafe extern "C-unwind" fn(A, B, C, D, E, F, G, H, I, J, K, L, M, N) -> Returns {
    const ARGUMENTS: usize = 14;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns> Function for unsafe extern "win64" fn() -> Returns {
    const ARGUMENTS: usize = 0;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A> Function for unsafe extern "win64" fn(A) -> Returns {
    const ARGUMENTS: usize = 1;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B> Function for unsafe extern "win64" fn(A, B) -> Returns {
    const ARGUMENTS: usize = 2;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C> Function for unsafe extern "win64" fn(A, B, C) -> Returns {
    const ARGUMENTS: usize = 3;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D> Function for unsafe extern "win64" fn(A, B, C, D) -> Returns {
    const ARGUMENTS: usize = 4;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E> Function for unsafe extern "win64" fn(A, B, C, D, E) -> Returns {
    const ARGUMENTS: usize = 5;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F> Function for unsafe extern "win64" fn(A, B, C, D, E, F) -> Returns {
    const ARGUMENTS: usize = 6;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G) -> Returns {
    const ARGUMENTS: usize = 7;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G, H> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G, H) -> Returns {
    const ARGUMENTS: usize = 8;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G, H, I> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G, H, I) -> Returns {
    const ARGUMENTS: usize = 9;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G, H, I, J> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G, H, I, J) -> Returns {
    const ARGUMENTS: usize = 10;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G, H, I, J, K> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G, H, I, J, K) -> Returns {
    const ARGUMENTS: usize = 11;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G, H, I, J, K, L) -> Returns {
    const ARGUMENTS: usize = 12;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L, M> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G, H, I, J, K, L, M) -> Returns {
    const ARGUMENTS: usize = 13;

    fn address(self) -> usize {
        self as usize
    }
}

#[cfg(target_arch = "x86_64")]
impl<Returns, A, B, C, D, E, F, G, H, I, J, K, L, M, N> Function for unsafe extern "win64" fn(A, B, C, D, E, F, G, H, I, J, K, L, M, N) -> Returns {
    const ARGUMENTS: usize = 14;

    fn address(self) -> usize {
        self as usize
    }
}

/// The [`Detour`] that is `$function`, a function of the C ABI with that
/// many arguments. A wrong count does not compile.
#[macro_export]
macro_rules! detour {
    ($function:expr, 0) => {
        $crate::Detour::of($function as unsafe extern "C" fn() -> _)
    };
    ($function:expr, 1) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_) -> _)
    };
    ($function:expr, 2) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _) -> _)
    };
    ($function:expr, 3) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _) -> _)
    };
    ($function:expr, 4) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _) -> _)
    };
    ($function:expr, 5) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _) -> _)
    };
    ($function:expr, 6) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _) -> _)
    };
    ($function:expr, 7) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _) -> _)
    };
    ($function:expr, 8) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _, _) -> _)
    };
    ($function:expr, 9) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _, _, _) -> _)
    };
    ($function:expr, 10) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _, _, _, _) -> _)
    };
    ($function:expr, 11) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _, _, _, _, _) -> _)
    };
    ($function:expr, 12) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _, _, _, _, _, _) -> _)
    };
    ($function:expr, 13) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _, _, _, _, _, _, _) -> _)
    };
    ($function:expr, 14) => {
        $crate::Detour::of($function as unsafe extern "C" fn(_, _, _, _, _, _, _, _, _, _, _, _, _, _) -> _)
    };
}

/// Redirects the function at `function` to `detour` and returns a pointer
/// that calls the original.
///
/// Refused when the function reads more arguments than the detour passes
/// on (see [`crate::arguments`]): the original would be called with
/// whatever the detour left where the others belong.
///
/// # Safety
/// No thread may run `function`, or any function hooked earlier, while this
/// runs: trampoline pages are briefly made writable. `detour` must have the
/// function's exact ABI.
pub unsafe fn hook(image: &Image, function: usize, detour: impl Into<Detour>) -> Result<usize, String> {
    let detour = detour.into();
    detour.passes_on_all(image, function)?;
    // SAFETY: this forwards the pre-entry and ABI requirements of `hook`.
    let original = unsafe { hook_entry(image, function, &absolute_jump(detour.address))? };
    record_detour(detour.address);
    Ok(original)
}

/// Installs a shorter entry jump for a checked Win64 function with no input
/// in RAX. The trampoline's jump back preserves the original register state.
///
/// # Safety
/// The requirements of [`hook`] apply, and the original entry must allow RAX
/// to be clobbered before its first instruction.
pub unsafe fn hook_with_scratch_rax(image: &Image, function: usize, detour: impl Into<Detour>) -> Result<usize, String> {
    let detour = detour.into();
    detour.passes_on_all(image, function)?;
    let mut jump = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xe0];
    jump[2..10].copy_from_slice(&detour.address.to_le_bytes());
    // SAFETY: caller checked the entry ABI and guaranteed exclusive access.
    let original = unsafe { hook_entry(image, function, &jump)? };
    record_detour(detour.address);
    Ok(original)
}

/// Installs a 5-byte `jmp rel32` entry, to a relay placed within reach that
/// jumps on to the detour, for a function whose first instructions that can
/// move are too short for [`hook`]'s jump: 2.0.101321's chat pane read
/// calls out 8 bytes in.
///
/// # Safety
/// The requirements of [`hook`] apply.
pub unsafe fn hook_near(image: &Image, function: usize, detour: impl Into<Detour>) -> Result<usize, String> {
    let detour = detour.into();
    detour.passes_on_all(image, function)?;
    let code = image
        .function_code(function)
        .ok_or_else(|| format!("{function:#x} is not a mapped function entry"))?;
    // Refused before any memory is placed for it.
    movable_prefix(&code[..code.len().min(SLOT - JUMP)], function, NEAR_JUMP)?;
    // SAFETY: the detour is valid code; the caller's guarantee.
    let relay = unsafe { place_relay(function, detour.address)? };
    let distance = i32::try_from((relay as i64).wrapping_sub((function + NEAR_JUMP) as i64))
        .map_err(|_| format!("the relay for {function:#x} is out of reach"))?;
    let mut jump = [0xe9, 0, 0, 0, 0];
    jump[1..].copy_from_slice(&distance.to_le_bytes());
    // SAFETY: as for `hook`; the relay continues at the detour.
    let original = unsafe { hook_entry(image, function, &jump)? };
    record_detour(detour.address);
    Ok(original)
}

/// Sends the one direct call at `site` (`call rel32`) to `detour`, through
/// a relay placed within reach, and returns the function it called. For a
/// callee [`hook`] cannot take at its entry, such as a leaf function with
/// no unwind entry; its other callers still reach it.
///
/// # Safety
/// No thread may run the call while it changes, and `detour` must take
/// and return what the callee does.
pub unsafe fn redirect_call(image: &Image, site: usize, detour: usize) -> Result<usize, String> {
    let callee = image.call_target(site).ok_or_else(|| format!("{site:#x} is not a direct call"))?;
    // SAFETY: the detour is valid code; the caller's guarantee.
    let relay = unsafe { place_relay(site, detour)? };
    // `call rel32` is five bytes, as `jmp rel32` is.
    let distance = i32::try_from((relay as i64).wrapping_sub((site + NEAR_JUMP) as i64))
        .map_err(|_| format!("the relay for {site:#x} is out of reach"))?;
    // SAFETY: the caller guarantees no thread runs the call while it changes.
    unsafe { image.patch(site + 1, &distance.to_le_bytes())? };
    record_detour(detour);
    Ok(callee)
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
    fn memory_is_found_past_what_is_taken_and_not_past_the_limit() {
        let first = allocate_above(0x1_0000_0000, 3 * PAGE, usize::MAX / 2).unwrap();
        assert!(first.is_multiple_of(GRANULARITY));
        let next = allocate_above(first, PAGE, usize::MAX / 2).unwrap();
        assert!(next >= first + 3 * PAGE);
        assert_eq!(allocate_above(first, PAGE, first + 3 * PAGE), None);
        assert!(allocate_near(first).unwrap().abs_diff(first) < REACH);
    }

    #[test]
    fn relays_are_placed_within_reach() {
        let near = relays_are_placed_within_reach as fn() as usize;
        let page = allocate_near(near).unwrap();
        assert!(page.abs_diff(near) < REACH, "{page:#x} is out of reach of {near:#x}");
        assert_eq!(page % GRANULARITY, 0);
    }

    static mut TARGET: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    fn target() -> [u8; 8] {
        // SAFETY: only these tests touch it, one at a time.
        unsafe { std::ptr::read_volatile(&raw const TARGET) }
    }

    /// One test, as the three steps share `TARGET`.
    #[test]
    fn a_transaction_changes_all_or_nothing() {
        let image = Image::main_module().unwrap();
        let address = (&raw const TARGET) as usize;
        // A second write that fails takes the first back with it.
        // SAFETY: nothing else reads `TARGET` while it changes.
        let (result, footprint) = unsafe {
            transaction(|| -> Result<(), String> {
                image.patch(address, &[9; 4])?;
                image.patch(address + 4, &[10; 4])?;
                Err("the second half is missing".into())
            })
        };
        assert_eq!(result, Err("the second half is missing".into()));
        assert_eq!(footprint, Footprint::default());
        assert_eq!(target(), [1, 2, 3, 4, 5, 6, 7, 8]);
        // So does a panic.
        // SAFETY: as above.
        let (result, _) = unsafe {
            transaction(|| -> Result<(), String> {
                image.patch(address, &[9; 8])?;
                panic!("installing failed");
            })
        };
        assert!(result.is_err());
        assert_eq!(target(), [1, 2, 3, 4, 5, 6, 7, 8]);
        // One that succeeds stays, and says what it wrote, inside another
        // that then fails too.
        // SAFETY: as above.
        let (outer, _) = unsafe {
            transaction(|| -> Result<(), String> {
                let (inner, footprint) = transaction(|| image.patch(address, &[9; 8]));
                assert_eq!((inner, footprint.written), (Ok(()), vec![address]));
                assert_eq!(target(), [9; 8]);
                Err("the outer install fails".into())
            })
        };
        assert!(outer.is_err());
        assert_eq!(target(), [1, 2, 3, 4, 5, 6, 7, 8]);
        // SAFETY: as above.
        let (result, footprint) = unsafe { transaction(|| image.patch(address, &[9; 8])) };
        assert_eq!((result, footprint.written), (Ok(()), vec![address]));
        assert_eq!(target(), [9; 8]);
    }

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
