//! `multi-voice`: each signed-in account can be in a voice call at once.
//!
//! Phoenix runs every signed-in account as a client of its own in one
//! process, and lets only one of them have a call: they share one voice
//! slot, an `Arc<Mutex<Option<Weak<Client>>>>` each client keeps a pointer
//! to (at `+0xf00` of its `ArcInner` in 2.0.101321, `+0xde8` in
//! 2.0.100863). Joining a call takes the slot and hands back the client
//! that had it, which the join then makes hang up ("voice: another client
//! in this process leaves its call for this join"). In 2.0.101321 the
//! client whose call it is must also keep the slot: the join gives up when
//! another account took it while it was connecting, and a client that lost
//! it no longer follows its own voice state from the gateway ("another
//! account took the voice slot").
//!
//! Every taking of the slot goes through one function whose first argument
//! is the client, `&Arc<Client>` (2.0.101321's also takes the holder it
//! expects), which locks the slot (`lock cmpxchg byte [slot + 0x10]`) and
//! stores the new holder at `slot + 0x18`. While a plugin asks, the host
//! runs first and gives the client about to take the slot one of its own:
//! a block laid out as the shared one, unlocked and held by no one, with a
//! strong count no drop brings to zero. Taking it hands back no other
//! account, so no call is hung up, and every check of the client's own call
//! finds the slot its own. Calls going on are left as they are when the
//! plugin is switched off; an account's slot is shared again the next time
//! it takes one, and that join makes the account holding the shared slot
//! hang up, as Phoenix does.
//!
//! Since 2.0.100863 a client has a second slot of the same kind, for the
//! voice engine: the client that starts the engine takes it, and then reads
//! the voice slot (`lea rcx, [client + voice slot]`) to learn whose call
//! the engine serves. Both takes start alike, `mov a, [rcx]; mov b, [a +
//! slot]; lock cmpxchg byte [b + 0x10]`, and store the client itself as
//! the holder, `mov [b + 0x18], a`; nothing else in Phoenix does both.
//! Found from where slots are locked: the voice slot's take is the only
//! one (0.1.0.2498, `+0xce8`), or the one whose slot the other take reads.
//! 2.0.100863 reaches its take only through a closure table, so the join's
//! calls do not lead to it; the join's log text only shows that the build
//! makes another account hang up.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// The join's log text, when it makes another account hang up.
pub(crate) const JOIN: &[u8] = b"voice: another client in this process leaves its call for this join";
/// `lock cmpxchg byte [base + 0x10], r8`, as a slot is locked: without and
/// with a REX prefix, and with the SIB byte an `r12` base needs.
pub(crate) const LOCKS: [Pattern; 3] =
    [Pattern::new("F0 0F B0 ?? 10"), Pattern::new("F0 ?? 0F B0 ?? 10"), Pattern::new("F0 ?? 0F B0 ?? 24 10")];

pub(crate) const TWEAK: Tweak = Tweak { title: "Voice on every account", sites: &["voice_slot_take"], find, check, install };

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_MULTI_VOICE,
    feature: "client.multi-voice",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

/// Whether a plugin asks.
static ON: AtomicBool = AtomicBool::new(false);
/// Whether the host has anything to do when the slot is taken: a plugin
/// asks, or an account still has a slot of its own to give back.
static BUSY: AtomicBool = AtomicBool::new(false);
/// The slot's offset in a client's `ArcInner`.
static OFFSET: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The slots the host made, each with the shared slot it stood in for.
static OWN: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
/// Whether a slot that did not look like one was already logged.
static ODD: AtomicBool = AtomicBool::new(false);

/// The slot's offsets the code may use: past the client's first fields,
/// inside its allocation.
const OFFSETS: std::ops::Range<usize> = 0x100..0x10000;
/// A strong count no number of clones and drops brings to zero.
const KEPT: usize = 1 << 40;

/// An `ArcInner<Mutex<Option<Weak<Client>>>>`, as Phoenix lays it out, with
/// room to spare.
#[repr(C)]
struct Slot {
    strong: AtomicUsize,
    weak: AtomicUsize,
    /// The mutex's state byte and its poison flag, then padding.
    lock: [u8; 8],
    /// `Option<Weak<Client>>`: 0 for no one.
    holder: AtomicUsize,
    spare: [usize; 4],
}

/// The instructions [`locks_slot`] looks through, and the most bytes they
/// take.
const PROLOGUE: usize = 28;
const PROLOGUE_BYTES: usize = PROLOGUE * 15;

/// Where `instruction` reads or writes memory at `[base + displacement]`
/// with no index: its base and displacement.
fn memory(instruction: &Instruction) -> Option<(Register, usize)> {
    let addresses = (0..instruction.op_count()).any(|operand| instruction.op_kind(operand) == OpKind::Memory);
    let plain = instruction.memory_index() == Register::None && !instruction.is_ip_rel_memory_operand();
    (addresses && plain).then(|| (instruction.memory_base(), instruction.memory_displacement64() as usize))
}

/// How a function reaches its client's slot, from its first instructions:
/// `mov client, [rcx]`, `mov slot, [client + offset]` and `lock cmpxchg
/// byte [slot + 0x10], r8`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reach {
    client: Register,
    slot: Register,
    offset: usize,
    /// Where the slot is locked, as an index into the function's code.
    locked: usize,
}

fn locks_slot(body: &[Instruction]) -> Option<Reach> {
    let mut client = None;
    let mut slot = None;
    for (index, instruction) in body.iter().enumerate().take(PROLOGUE) {
        match (instruction.code(), memory(instruction)) {
            (Code::Mov_r64_rm64, Some((Register::RCX, 0))) => client = Some(instruction.op0_register()),
            (Code::Mov_r64_rm64, Some((base, offset))) if Some(base) == client && OFFSETS.contains(&offset) => {
                slot = Some((instruction.op0_register(), offset));
            }
            (Code::Cmpxchg_rm8_r8, Some((base, 0x10))) if instruction.has_lock_prefix() => {
                let (client, (slot, offset)) = (client?, slot?);
                return (slot == base).then_some(Reach { client, slot, offset, locked: index });
            }
            _ => {}
        }
    }
    None
}

/// The function at `function`, decoded, if it starts by locking its
/// client's slot. Only a function's first instructions are decoded until
/// they match.
fn slot_function(image: &Image, function: usize) -> Option<(Vec<Instruction>, Reach)> {
    let (start, end) = image.function(function)?;
    if start != function {
        return None;
    }
    let prologue: Vec<Instruction> =
        crate::code::instructions(image.read(function, PROLOGUE_BYTES.min(end - start))?, function).take(PROLOGUE).collect();
    locks_slot(&prologue)?;
    let body = crate::code::function(image, function)?;
    let reach = locks_slot(&body)?;
    Some((body, reach))
}

/// Whether `body`, once it has locked the slot, stores the client itself as
/// the holder, `mov [slot + 0x18], client`, as a take does. A release
/// stores no one.
fn stores_client(body: &[Instruction], reach: Reach) -> bool {
    body[reach.locked..].iter().any(|instruction| {
        instruction.code() == Code::Mov_rm64_r64
            && memory(instruction) == Some((reach.slot, 0x18))
            && instruction.op1_register() == reach.client
    })
}

/// The function at `function` and how it reaches the slot, when it takes
/// the slot.
fn takes_slot(image: &Image, function: usize) -> Option<(Vec<Instruction>, Reach)> {
    let (body, reach) = slot_function(image, function)?;
    stores_client(&body, reach).then_some((body, reach))
}

/// Every function taking a slot of its client, found from where slots are
/// locked.
fn takers(image: &Image) -> Vec<(usize, Vec<Instruction>, Reach)> {
    let functions: BTreeSet<usize> = LOCKS
        .iter()
        .flat_map(|&pattern| image.scan(pattern))
        .filter_map(|lock| image.function(lock).map(|(start, _)| start))
        .collect();
    functions
        .into_iter()
        .filter_map(|function| takes_slot(image, function).map(|(body, reach)| (function, body, reach)))
        .collect()
}

/// Whether `body` takes the address of the slot at `offset` of its client,
/// `lea r, [client + offset]`, as the voice engine's take does to read the
/// voice slot.
fn reads_slot(body: &[Instruction], client: Register, offset: usize) -> bool {
    body.iter().any(|instruction| instruction.code() == Code::Lea_r64_m && memory(instruction) == Some((client, offset)))
}

/// The join: the one function loading [`JOIN`].
fn join(image: &Image) -> Result<usize, String> {
    let mut functions: Vec<usize> = image
        .lea_references(&image.find_data(JOIN))
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    match functions[..] {
        [one] => Ok(one),
        [] => Err("Phoenix has no join that makes another account hang up".into()),
        _ => Err(format!("{} functions log the join that makes another account hang up, not 1", functions.len())),
    }
}

/// The function taking the voice slot, and the slot's offset: the only
/// function taking a slot, or, where the voice engine has a slot too (from
/// 2.0.100863), the one whose slot the other take reads.
fn site(image: &Image) -> Result<(usize, usize), String> {
    join(image)?;
    let takers = takers(image);
    let voice: Vec<(usize, usize)> = match &takers[..] {
        [(function, _, reach)] => vec![(*function, reach.offset)],
        _ => takers
            .iter()
            .filter(|(_, _, reach)| {
                takers.iter().any(|(_, body, other)| other.offset != reach.offset && reads_slot(body, other.client, reach.offset))
            })
            .map(|(function, _, reach)| (*function, reach.offset))
            .collect(),
    };
    match voice[..] {
        [one] => Ok(one),
        [] => Err(format!("of {} functions taking a slot, none takes one the voice engine reads", takers.len())),
        _ => Err(format!("{} functions take a slot the voice engine reads, not 1", voice.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    vec![site(image).map(|(taker, _)| taker)]
}

/// The code at the cached site still takes a slot. The cache is of this
/// very build, so a search again would only find the same function.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    takes_slot(image, sites[0]).map(|_| ()).ok_or_else(|| "the function taking the voice slot changed".into())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let (_, reach) = takes_slot(image, sites[0]).ok_or("the function taking the voice slot changed")?;
    OFFSET.store(reach.offset, Ordering::Release);
    // SAFETY: the caller guarantees no thread runs the function; the stub
    // keeps every argument for the original.
    let original = unsafe { protoncord_hook::hook(image, sites[0], take_entry as *const () as usize)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// Before the slot is taken, while the host has something to do, hands the
/// client to [`settle`]; then takes the slot as Phoenix would.
#[unsafe(naked)]
unsafe extern "C" fn take_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {busy}], 0",
        "jne 2f",
        "jmp qword ptr [rip + {original}]",
        "2:",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x28",
        "call {settle}",
        "add rsp, 0x28",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "jmp qword ptr [rip + {original}]",
        busy = sym BUSY,
        original = sym ORIGINAL,
        settle = sym settle,
    )
}

/// Gives the client (`&Arc<Client>`) a slot of its own while a plugin
/// asks, or the shared slot back once none does.
extern "C" fn settle(client: usize) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `client` is the slot taker's first argument, as the code
        // found reads it: a pointer to the client's `Arc`, whose
        // allocation holds the slot's pointer at the offset found.
        let field = unsafe { slot_field(client) };
        if let Some(field) = field {
            give(field);
        }
    });
}

/// The client's slot pointer, if `client` leads to one.
///
/// # Safety
/// `client` must be `0` or point to an `Arc` whose allocation is at least
/// the slot's offset and a pointer long.
unsafe fn slot_field(client: usize) -> Option<&'static AtomicUsize> {
    let offset = OFFSET.load(Ordering::Acquire);
    if client == 0 || !client.is_multiple_of(8) || offset == 0 {
        return None;
    }
    // SAFETY: the caller's guarantee.
    let inner = unsafe { (client as *const usize).read() };
    if inner == 0 || !inner.is_multiple_of(8) {
        return None;
    }
    // SAFETY: as above; the field is a pointer, read and written whole.
    Some(unsafe { &*((inner + offset) as *const AtomicUsize) })
}

/// Makes the slot `field` points to the one the client should have now.
fn give(field: &AtomicUsize) {
    let mut own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
    let on = ON.load(Ordering::Acquire);
    let current = field.load(Ordering::Acquire);
    match (on, own.get(&current).copied()) {
        (true, None) => {
            // SAFETY: `current` is the client's own slot pointer, which
            // Phoenix keeps alive for as long as the client.
            if !unsafe { looks_like_a_slot(current) } {
                if !ODD.swap(true, Ordering::Relaxed) {
                    crate::log("client", "WARN", "an account's voice slot is not laid out as expected; its calls are left to Phoenix");
                }
                return;
            }
            let slot = Box::leak(Box::new(Slot {
                strong: AtomicUsize::new(KEPT),
                weak: AtomicUsize::new(1),
                lock: [0; 8],
                holder: AtomicUsize::new(0),
                spare: [0; 4],
            })) as *mut Slot as usize;
            own.insert(slot, current);
            field.store(slot, Ordering::Release);
            crate::log("client", "INFO", "an account takes a voice slot of its own: joining a call hangs up no other account");
        }
        (false, Some(shared)) => {
            // The block stays: a thread may still be reading it, and its
            // holder may name the account. It is a few dozen bytes.
            field.store(shared, Ordering::Release);
            own.remove(&current);
            // Under the lock, as `apply` sets it.
            BUSY.store(ON.load(Ordering::Acquire) || !own.is_empty(), Ordering::Release);
            crate::log("client", "INFO", "an account shares the voice slot again: joining a call hangs up the account holding it");
        }
        _ => {}
    }
}

/// Whether `slot` looks like Phoenix's voice slot: an `Arc` with sane
/// counts whose mutex state and poison flag are what a mutex can hold.
///
/// # Safety
/// `slot` must be `0` or point to readable memory of at least 0x20 bytes.
unsafe fn looks_like_a_slot(slot: usize) -> bool {
    if slot == 0 || !slot.is_multiple_of(8) {
        return false;
    }
    // SAFETY: the caller's guarantee.
    let (strong, weak, state, poisoned) = unsafe {
        let words = slot as *const usize;
        let bytes = slot as *const u8;
        (words.read(), words.add(1).read(), bytes.add(0x10).read(), bytes.add(0x11).read())
    };
    (1..1 << 32).contains(&strong) && (1..1 << 32).contains(&weak) && state <= 2 && poisoned <= 1
}

fn apply(value: Option<&str>) {
    let on = value.is_some();
    ON.store(on, Ordering::Release);
    {
        let own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
        BUSY.store(on || !own.is_empty(), Ordering::Release);
    }
    if on {
        crate::log("client", "INFO", "each account can be in a call at once: a join hangs up no other account");
    } else {
        crate::log("client", "INFO", "a join hangs up another account's call again");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every build whose join makes another account hang up has the slot;
    /// older ones run one account and are not offered the tweak.
    #[test]
    fn finds_the_voice_slot_on_every_windows_build() {
        for path in crate::windows_builds() {
            let target = path.display().to_string();
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let started = std::time::Instant::now();
            let found = site(&image);
            if image.find_data(JOIN).is_empty() {
                assert!(found.is_err(), "{target}: a voice slot was found in a build without one");
                eprintln!("{target}: one account, no voice slot to share");
                continue;
            }
            let (taker, offset) = found.unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &[taker]).unwrap_or_else(|error| panic!("{target}: {error}"));
            assert_eq!(takes_slot(&image, taker).map(|(_, reach)| reach.offset), Some(offset));
            eprintln!(
                "{target}: the voice slot is taken at {:x}, at +{offset:#x} of a client ({:?})",
                taker - image.base(),
                started.elapsed()
            );
        }
    }

    /// 2.0.100863's take, shortened: the client from `[rcx]`, its slot, the
    /// lock (the SIB form an `r12` base needs), then the holder; `holder`
    /// is the `mov [r12 + 0x18], reg` stored, and a `lea` of another slot
    /// follows.
    fn take(holder: [u8; 5]) -> Vec<Instruction> {
        let mut code = vec![
            0x48, 0x8b, 0x39, // mov rdi, [rcx]
            0x4c, 0x8b, 0xa7, 0x00, 0x0f, 0x00, 0x00, // mov r12, [rdi + 0xf00]
            0xb1, 0x01, // mov cl, 1
            0x31, 0xc0, // xor eax, eax
            0xf0, 0x41, 0x0f, 0xb0, 0x4c, 0x24, 0x10, // lock cmpxchg [r12 + 0x10], cl
        ];
        code.extend(holder);
        code.extend([0x48, 0x8d, 0x8f, 0x18, 0x0f, 0x00, 0x00, 0xc3]); // lea rcx, [rdi + 0xf18]; ret
        crate::code::instructions(&code, 0x1000).collect()
    }

    #[test]
    fn a_take_stores_its_own_client() {
        let body = take([0x49, 0x89, 0x7c, 0x24, 0x18]); // mov [r12 + 0x18], rdi
        let reach = locks_slot(&body).unwrap();
        assert_eq!(reach, Reach { client: Register::RDI, slot: Register::R12, offset: 0xf00, locked: 4 });
        assert!(stores_client(&body, reach));
        assert!(reads_slot(&body, reach.client, 0xf18));
        assert!(!reads_slot(&body, reach.client, 0xf00));
        // Storing another register is no take.
        let other = take([0x49, 0x89, 0x74, 0x24, 0x18]); // mov [r12 + 0x18], rsi
        assert!(!stores_client(&other, locks_slot(&other).unwrap()));
    }

    #[test]
    fn a_slot_of_its_own_reads_as_a_slot() {
        let slot = Slot {
            strong: AtomicUsize::new(KEPT),
            weak: AtomicUsize::new(1),
            lock: [0; 8],
            holder: AtomicUsize::new(0),
            spare: [0; 4],
        };
        assert_eq!(std::mem::offset_of!(Slot, lock), 0x10);
        assert_eq!(std::mem::offset_of!(Slot, holder), 0x18);
        // The host's own slot has a count past what Phoenix's would.
        assert!(!unsafe { looks_like_a_slot(&slot as *const Slot as usize) });
        let shared = Slot { strong: AtomicUsize::new(3), ..slot };
        assert!(unsafe { looks_like_a_slot(&shared as *const Slot as usize) });
        let locked = Slot { lock: [3, 0, 0, 0, 0, 0, 0, 0], strong: AtomicUsize::new(3), ..shared };
        assert!(!unsafe { looks_like_a_slot(&locked as *const Slot as usize) });
    }

    #[test]
    fn an_account_gets_a_slot_of_its_own_and_gives_it_back() {
        let shared = Box::leak(Box::new(Slot {
            strong: AtomicUsize::new(2),
            weak: AtomicUsize::new(1),
            lock: [0; 8],
            holder: AtomicUsize::new(0),
            spare: [0; 4],
        })) as *mut Slot as usize;
        let field = Box::leak(Box::new(AtomicUsize::new(shared)));
        apply(Some(""));
        give(field);
        let own = field.load(Ordering::Acquire);
        assert_ne!(own, shared);
        assert_eq!(unsafe { (*(own as *const Slot)).strong.load(Ordering::Relaxed) }, KEPT);
        assert_eq!(unsafe { (*(own as *const Slot)).holder.load(Ordering::Relaxed) }, 0);
        give(field);
        assert_eq!(field.load(Ordering::Acquire), own, "a second taking keeps the slot it has");
        apply(None);
        assert!(BUSY.load(Ordering::Acquire), "the account still has its own slot to give back");
        give(field);
        assert_eq!(field.load(Ordering::Acquire), shared);
        assert!(!BUSY.load(Ordering::Acquire));
    }
}
