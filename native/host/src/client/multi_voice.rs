//! `multi-voice`: each signed-in account can be in a voice call at once.
//!
//! Phoenix runs every signed-in account as a client of its own in one
//! process, and lets only one of them have a call: they share one voice
//! slot, an `Arc<Mutex<Option<Weak<Client>>>>` each client keeps a pointer
//! to (at `+0xf00` of its `ArcInner` in 2.0.101321, `+0xde8` in
//! 2.0.100863). Joining a call takes the slot and hands back the client
//! that had it, which the join then makes hang up ("voice: another client
//! in this process leaves its call for this join").
//!
//! Every taking of the slot goes through one function whose first argument
//! is the client, `&Arc<Client>`, which locks the slot (`lock cmpxchg byte
//! [slot + 0x10]`) and stores the new holder at `slot + 0x18`. 2.0.101321's
//! also takes a count it expects: each take adds one to a count of takes
//! kept beside the slot (`+0xf28`), and a join, or the account's own voice
//! state from the gateway, gives way when another take moved it since it
//! was read ("another account took the voice slot"). While a plugin asks,
//! the host runs first and gives the client about to take the slot one of
//! its own: a block laid out as the shared one, unlocked and held by no
//! one, with a strong count no drop brings to zero. Taking it hands back no
//! other account, so no call is hung up, and the check whether the client
//! holds the slot (`fn(&Arc<Client>) -> bool`) says yes for each account in
//! a call. The count of takes and the voice engine's slot stay as
//! Phoenix's, so a take on one account still makes a join another account
//! is connecting give way, if the count is shared as its log text says.
//! Calls going on are left as they are when the plugin is switched off; an
//! account's slot is shared again the next time it takes one, and that
//! join makes the account holding the shared slot hang up, as Phoenix does.
//!
//! Since 2.0.100863 a client has a second slot of the same kind, for the
//! voice engine: the client that starts the engine takes it, and then reads
//! the voice slot (`lea rcx, [client + voice slot]`) to learn whose call
//! the engine serves. Both takes start alike, `mov a, [rcx]; mov b, [a +
//! slot]; lock cmpxchg byte [b + 0x10]`, and store the client itself as
//! the holder, `mov [b + 0x18], a`; nothing else in Phoenix does both.
//! Found from where slots are locked: the voice slot's take is the one
//! whose slot the other take reads, or the only one (0.1.0.2498, `+0xce8`)
//! when it reads no other slot, so a build where only the engine's take is
//! found gets no tweak. 2.0.100863 reaches its take only through a closure
//! table, so the join's calls do not lead to it; the join's log text only
//! shows that the build makes another account hang up.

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
/// asks, or the host has made a slot an account may still point to.
static BUSY: AtomicBool = AtomicBool::new(false);
/// The slot's offset in a client's `ArcInner`.
static OFFSET: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The slots the host made. They are kept: a client's field copied from
/// another's may still point to one, and each is a few dozen bytes.
static OWN: Mutex<BTreeMap<usize, Made>> = Mutex::new(BTreeMap::new());
/// Whether a slot that did not look like one was already logged.
static ODD: AtomicBool = AtomicBool::new(false);

/// A slot the host made.
#[derive(Clone, Copy, Debug)]
struct Made {
    /// The shared slot it stands in for.
    shared: usize,
    /// The client's field it was made for.
    field: usize,
}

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

impl Slot {
    /// A slot of one's own: unlocked, held by no one, never freed.
    fn own() -> Self {
        Self { strong: AtomicUsize::new(KEPT), weak: AtomicUsize::new(1), lock: [0; 8], holder: AtomicUsize::new(0), spare: [0; 4] }
    }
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
/// `mov client, [rcx]` with `rcx` still the first argument, `mov slot,
/// [client + offset]` and `lock cmpxchg byte [slot + 0x10], r8`, each
/// register unchanged in between.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reach {
    client: Register,
    slot: Register,
    offset: usize,
    /// Where the slot is locked, as an index into the function's code.
    locked: usize,
}

fn locks_slot(body: &[Instruction]) -> Option<Reach> {
    use crate::code::last_write;
    let mut client = None;
    let mut slot = None;
    for (index, instruction) in body.iter().enumerate().take(PROLOGUE) {
        match (instruction.code(), memory(instruction)) {
            (Code::Mov_r64_rm64, Some((Register::RCX, 0))) if last_write(body, index, Register::RCX).is_none() => {
                client = Some((instruction.op0_register(), index));
            }
            (Code::Mov_r64_rm64, Some((base, offset)))
                if client.is_some_and(|(client, loaded)| client == base && last_write(body, index, base) == Some(loaded))
                    && OFFSETS.contains(&offset) =>
            {
                slot = Some((instruction.op0_register(), offset, index));
            }
            (Code::Cmpxchg_rm8_r8, Some((base, 0x10))) if instruction.has_lock_prefix() => {
                let ((client, _), (slot, offset, loaded)) = (client?, slot?);
                return (slot == base && last_write(body, index, base) == Some(loaded))
                    .then_some(Reach { client, slot, offset, locked: index });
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

/// A function locking a slot of its client: its address, code and how it
/// reaches the slot.
type Locker = (usize, Vec<Instruction>, Reach);

/// Every function locking a slot of its client, found from where slots are
/// locked: the takes, and the checks and releases of each slot.
fn lockers(image: &Image) -> Vec<Locker> {
    let functions: BTreeSet<usize> = LOCKS
        .iter()
        .flat_map(|&pattern| image.scan(pattern))
        .filter_map(|lock| image.function(lock).map(|(start, _)| start))
        .collect();
    functions
        .into_iter()
        .filter_map(|function| slot_function(image, function).map(|(body, reach)| (function, body, reach)))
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

/// The function taking the voice slot, and the slot's offset, among the
/// functions locking a slot: the take whose slot another take reads, where
/// the voice engine has a slot too (from 2.0.100863), or else the only
/// take, if it reads no slot of another. A lone take that reads one may be
/// the engine's, whose slot is not the one to give each account.
fn voice_take(lockers: &[Locker]) -> Result<(usize, usize), String> {
    let takers: Vec<&Locker> = lockers.iter().filter(|(_, body, reach)| stores_client(body, *reach)).collect();
    let voice: Vec<(usize, usize)> = match &takers[..] {
        [(function, body, reach)] => {
            let slots: BTreeSet<usize> = lockers.iter().map(|(_, _, other)| other.offset).filter(|&offset| offset != reach.offset).collect();
            if slots.iter().any(|&offset| reads_slot(body, reach.client, offset)) {
                return Err("the one function taking a slot reads another slot, as the voice engine's take does".into());
            }
            vec![(*function, reach.offset)]
        }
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

/// The function taking the voice slot, and the slot's offset.
fn site(image: &Image) -> Result<(usize, usize), String> {
    join(image)?;
    voice_take(&lockers(image))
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
/// client to [`settle`]; then takes the slot as Phoenix would. The argument
/// registers are kept, so every build's take gets its own arguments, however
/// many it has, and returns straight to its caller.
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
        if let Some((level, news)) = field.and_then(give) {
            crate::log("client", level, news);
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

/// Makes the slot `field` points to the one the client should have now,
/// and says what changed, if anything did, with the log level to say it at.
fn give(field: &AtomicUsize) -> Option<(&'static str, &'static str)> {
    let address = field as *const AtomicUsize as usize;
    let mut own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
    let on = ON.load(Ordering::Acquire);
    let current = field.load(Ordering::Acquire);
    match (on, own.get(&current).copied()) {
        // A slot of its own already.
        (true, Some(made)) if made.field == address => None,
        // The shared slot, or another account's own slot copied into this
        // client: a new one, standing in for the shared slot.
        (true, made) => {
            let shared = match made {
                Some(made) => made.shared,
                // SAFETY: `current` is the client's own slot pointer, which
                // Phoenix keeps alive for as long as the client.
                None if unsafe { looks_like_a_slot(current) } => current,
                None => {
                    return (!ODD.swap(true, Ordering::Relaxed))
                        .then_some(("WARN", "an account's voice slot is not laid out as expected; its calls are left to Phoenix"));
                }
            };
            // The count the field held of `current` is left as it is, so a
            // shared slot the host stands in for is never freed.
            let slot = Box::leak(Box::new(Slot::own())) as *mut Slot as usize;
            own.insert(slot, Made { shared, field: address });
            field.store(slot, Ordering::Release);
            Some(("INFO", "an account takes a voice slot of its own: joining a call hangs up no other account"))
        }
        (false, Some(made)) => {
            // The field gets a strong count of the shared slot, as a clone
            // would: a field copied from another account's had none. The
            // slot it leaves stays, as a thread may still be reading it.
            // SAFETY: the shared slot is alive: the count the first field
            // the host stood in for held of it is never dropped.
            unsafe { &*(made.shared as *const AtomicUsize) }.fetch_add(1, Ordering::Relaxed);
            field.store(made.shared, Ordering::Release);
            Some(("INFO", "an account shares the voice slot again: joining a call hangs up the account holding it"))
        }
        (false, None) => None,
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

    /// A function shaped as Phoenix's takes: the client from `[rcx]`, its
    /// slot at `slot`, the lock (the SIB form an `r12` base needs), then
    /// `holder`, the `mov [r12 + 0x18], reg` stored, and `lea rcx, [rdi +
    /// reads]`, as the engine's take reads the voice slot.
    fn take(slot: u32, holder: [u8; 5], reads: u32) -> Vec<u8> {
        let mut code = vec![0x48, 0x8b, 0x39]; // mov rdi, [rcx]
        code.extend([0x4c, 0x8b, 0xa7]); // mov r12, [rdi + slot]
        code.extend(slot.to_le_bytes());
        code.extend([
            0xb1, 0x01, // mov cl, 1
            0x31, 0xc0, // xor eax, eax
            0xf0, 0x41, 0x0f, 0xb0, 0x4c, 0x24, 0x10, // lock cmpxchg [r12 + 0x10], cl
        ]);
        code.extend(holder);
        code.extend([0x48, 0x8d, 0x8f]); // lea rcx, [rdi + reads]
        code.extend(reads.to_le_bytes());
        code.push(0xc3); // ret
        code
    }

    fn decode(code: &[u8]) -> Vec<Instruction> {
        crate::code::instructions(code, 0x1000).collect()
    }

    /// `mov [r12 + 0x18], rdi`: the client itself.
    const STORES_CLIENT: [u8; 5] = [0x49, 0x89, 0x7c, 0x24, 0x18];

    #[test]
    fn a_take_stores_its_own_client() {
        let body = decode(&take(0xf00, STORES_CLIENT, 0xf18));
        let reach = locks_slot(&body).unwrap();
        assert_eq!(reach, Reach { client: Register::RDI, slot: Register::R12, offset: 0xf00, locked: 4 });
        assert!(stores_client(&body, reach));
        assert!(reads_slot(&body, reach.client, 0xf18));
        assert!(!reads_slot(&body, reach.client, 0xf00));
        // Storing another register is no take.
        let other = decode(&take(0xf00, [0x49, 0x89, 0x74, 0x24, 0x18], 0xf18)); // mov [r12 + 0x18], rsi
        assert!(!stores_client(&other, locks_slot(&other).unwrap()));
        // Nor is a function whose `rcx` is no longer its first argument.
        let moved = decode(&[&[0x48, 0x89, 0xd1][..], &take(0xf00, STORES_CLIENT, 0xf18)[..]].concat()); // mov rcx, rdx
        assert_eq!(locks_slot(&moved), None);
    }

    /// Of the engine's take and the voice slot's, the voice slot's is the
    /// one the other reads; a lone take is used only if it reads no other
    /// slot, so the engine's alone is never taken for the voice slot's.
    #[test]
    fn the_voice_slot_is_the_one_the_engine_reads() {
        let locker = |function: usize, code: Vec<u8>| {
            let body = decode(&code);
            let reach = locks_slot(&body).unwrap();
            (function, body, reach)
        };
        let voice = locker(1, take(0xf00, STORES_CLIENT, 0xf00));
        let engine = locker(2, take(0xf18, STORES_CLIENT, 0xf00));
        let check = locker(3, take(0xf00, [0x90; 5], 0xf00));
        assert_eq!(voice_take(&[voice.clone(), engine.clone(), check.clone()]), Ok((1, 0xf00)));
        assert_eq!(voice_take(&[voice.clone(), check.clone()]), Ok((1, 0xf00)));
        assert!(voice_take(&[engine.clone(), check.clone()]).is_err());
        assert!(voice_take(&[check]).is_err());
    }

    #[test]
    fn a_slot_of_its_own_reads_as_a_slot() {
        let slot = Slot::own();
        assert_eq!(std::mem::offset_of!(Slot, lock), 0x10);
        assert_eq!(std::mem::offset_of!(Slot, holder), 0x18);
        // The host's own slot has a count past what Phoenix's would.
        assert!(!unsafe { looks_like_a_slot(&slot as *const Slot as usize) });
        let shared = Slot { strong: AtomicUsize::new(3), ..slot };
        assert!(unsafe { looks_like_a_slot(&shared as *const Slot as usize) });
        let locked = Slot { lock: [3, 0, 0, 0, 0, 0, 0, 0], strong: AtomicUsize::new(3), ..shared };
        assert!(!unsafe { looks_like_a_slot(&locked as *const Slot as usize) });
    }

    /// One test, as the tweak's state is the process's.
    #[test]
    fn an_account_gets_a_slot_of_its_own_and_gives_it_back() {
        let shared = Box::leak(Box::new(Slot { strong: AtomicUsize::new(2), ..Slot::own() })) as *mut Slot as usize;
        let strong = || unsafe { (*(shared as *const Slot)).strong.load(Ordering::Relaxed) };
        let field = Box::leak(Box::new(AtomicUsize::new(shared)));
        apply(Some(""));
        assert!(give(field).is_some());
        let own = field.load(Ordering::Acquire);
        assert_ne!(own, shared);
        assert_eq!(unsafe { (*(own as *const Slot)).strong.load(Ordering::Relaxed) }, KEPT);
        assert_eq!(unsafe { (*(own as *const Slot)).holder.load(Ordering::Relaxed) }, 0);
        assert_eq!(give(field), None);
        assert_eq!(field.load(Ordering::Acquire), own, "a second taking keeps the slot it has");
        // A client whose field was copied from that account's gets a slot
        // of its own too, not the other account's.
        let copied = Box::leak(Box::new(AtomicUsize::new(own)));
        assert!(give(copied).is_some());
        let second = copied.load(Ordering::Acquire);
        assert!(second != own && second != shared);
        apply(None);
        assert!(BUSY.load(Ordering::Acquire), "the accounts still have slots of their own to give back");
        assert!(give(field).is_some());
        assert!(give(copied).is_some());
        assert_eq!((field.load(Ordering::Acquire), copied.load(Ordering::Acquire)), (shared, shared));
        // Each field given the shared slot back holds a count of it.
        assert_eq!(strong(), 4);
        assert_eq!(give(field), None);
        assert!(BUSY.load(Ordering::Acquire), "a copy of a slot the host made may still be taken");
    }
}
