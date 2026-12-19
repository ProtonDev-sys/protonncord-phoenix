//! Listen Along starts at the host's position on accounts without Premium.
//!
//! Phoenix joins a Listen Along with `PUT /me/player/play` carrying
//! `position_ms`, the time since the host's track started. Spotify accepts
//! that from an account without Premium (once `protoncord.spotify` stores it
//! as Premium) but starts the track at 0, and Phoenix sends nothing after
//! the play to correct it.
//!
//! Each Spotify request Phoenix makes is a small future polled by one
//! function per copy of the Spotify code (four in 0.1.0.2498): it takes the
//! request's JSON body, its fixed parts and its route, and resolves to
//! `Ok(())` or an error. While `SPOTIFY_PREMIUM` is on, the detour notes the
//! `position_ms` of a play when it first polls it; when the play succeeds,
//! it reuses the finished future for `PUT /me/player/seek` to that position
//! plus the time since, through Phoenix's own client and authorisation, and
//! only then hands Phoenix the play's result. The seek's own result is
//! logged and never reaches Phoenix.

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};
use protoncord_hook::{Image, memory};
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

/// The play route's format template: its length, the text, an argument.
const PLAY_ROUTE: &[u8] = b"\x1a/me/player/play?device_id=\xc0";
const PLAY_PREFIX: &[u8] = b"/me/player/play?device_id=";
const POSITION: &[u8] = b"position_ms";
/// The most a request future's state byte is into it: it is the poll's
/// first dispatch (`movzx eax, byte [future + state]`), at 0x2c0 until
/// 2.0.100863 and 0x308 since 2.0.101321, and is read from the poll.
const MOST_STATE: usize = 0x1000;
/// How far after the body the route (a pointer and a length, borrowed from
/// the caller) is: at 0x78 with the body at the future's start until
/// 2.0.101652, at 0x88 since 2.0.101989, which puts a 16-byte `Option` the
/// caller copies in (and keeps a copy of) before the body. The body's place
/// is read from the poll.
const ROUTE_AFTER_BODY: usize = 0x78;
/// The poll's output: a 32-bit tag (-1 `Ok`, -2 pending), then the error.
const OUTPUT: usize = 0x80;
const OK: i32 = -1;
const PENDING: i32 = -2;
/// The body, an `Option<serde_json::Value>`, first word -1 for none.
const NO_BODY: u64 = u64::MAX;
/// `serde_json::Value::Number` of a `u64`: this tag, 0, the value.
const NUMBER: u64 = 0x8000_0000_0000_0002;
/// An object's entries: key `String`, value `Value` at +0x18.
const ENTRY: usize = 0x68;
/// A position this close to the start is left as Spotify plays it.
const MIN_SEEK_MS: u64 = 2_000;
const SLOTS: usize = 4;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Listen Along position",
    sites: &[
        "spotify_request_1",
        "spotify_request_2",
        "spotify_request_3",
        "spotify_request_4",
    ],
    find,
    check,
    install,
};

type PollFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut c_void) -> *mut u8;

static ORIGINALS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
/// Where each slot's future keeps its state byte, body and route.
static STATES: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static BODIES: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static ROUTES: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];

/// Where a request future keeps what the detour reads and writes, as its
/// poll's code shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    /// The state byte, 0 before the first poll.
    state: usize,
    /// The body, an `Option<serde_json::Value>`.
    body: usize,
    /// The route.
    route: usize,
}

impl Layout {
    fn of(slot: usize) -> Self {
        Layout {
            state: STATES[slot].load(Ordering::Acquire),
            body: BODIES[slot].load(Ordering::Acquire),
            route: ROUTES[slot].load(Ordering::Acquire),
        }
    }

    fn store(self, slot: usize) {
        STATES[slot].store(self.state, Ordering::Release);
        BODIES[slot].store(self.body, Ordering::Release);
        ROUTES[slot].store(self.route, Ordering::Release);
    }
}

/// A play being sent: where it should start, and when that was worked out.
struct Play {
    position_ms: u64,
    since: Instant,
    device: String,
}

/// A seek sent in a play's finished future, and the play's result to hand
/// Phoenix when it is done.
struct Seek {
    /// The seek's route, which the future borrows until it is done.
    _route: Box<[u8]>,
    play: [u8; OUTPUT],
}

/// By the future's address.
static PLAYS: Mutex<Option<HashMap<usize, Play>>> = Mutex::new(None);
static SEEKS: Mutex<Option<HashMap<usize, Seek>>> = Mutex::new(None);

/// Where the future the poll in `body` is given keeps its state byte (the
/// byte it dispatches on first), body and route, if it polls a Spotify
/// request future of the known layout.
fn request_poll_layout(body: &[Instruction]) -> Option<Layout> {
    let state = body.iter().enumerate().take(32).find_map(|(index, i)| {
        (i.code() == Code::Movzx_r32_rm8
            && i.memory_index() == Register::None
            && code::argument_in(body, index, i.memory_base()) == Some(Register::RDX))
        .then(|| i.memory_displacement64() as usize)
        .filter(|state| (0x10..MOST_STATE).contains(state))
    })?;
    let reads = |offset: usize, codes: &[Code]| {
        body.iter().enumerate().any(|(index, i)| {
            codes.contains(&i.code())
                && i.op1_kind() == OpKind::Memory
                && i.memory_index() == Register::None
                && i.memory_displacement64() as usize == offset
                && code::argument_in(body, index, i.memory_base()) == Some(Register::RDX)
        })
    };
    // Its first poll moves the body out first: `rep movsb` (or `movsq`
    // since 2.0.101652) from where `rsi` was just set to the body.
    let moved = body.iter().enumerate().find_map(|(index, i)| {
        (i.has_rep_prefix() && matches!(i.mnemonic(), Mnemonic::Movsb | Mnemonic::Movsq)).then_some(())?;
        future_field(body, code::last_write(body, index, Register::RSI)?)
    })?;
    // The route is read as two words until 2.0.101652, as one 16-byte
    // load since 2.0.101989.
    let route = moved + ROUTE_AFTER_BODY;
    let reads_route = (reads(route, &[Code::Mov_r64_rm64]) && reads(route + 8, &[Code::Mov_r64_rm64]))
        || reads(route, &[Code::Movups_xmm_xmmm128, Code::Movdqu_xmm_xmmm128]);
    (moved < state && moved.is_multiple_of(8) && reads_route).then_some(Layout { state, body: moved, route })
}

/// The field of the future `rsi` is set to at `body[at]`: the future itself
/// (`mov rsi, future`), held in a register or, since 2.0.101652, in the
/// frame slot it was kept in at the entry; or since 2.0.101989 a field past
/// its start (`lea rsi, [future + disp]`).
fn future_field(body: &[Instruction], at: usize) -> Option<usize> {
    let set = &body[at];
    if set.op0_kind() != OpKind::Register || set.op0_register() != Register::RSI {
        return None;
    }
    let from_future = match (set.mnemonic(), set.op1_kind()) {
        (Mnemonic::Mov, OpKind::Register) => code::argument_in(body, at, set.op1_register()) == Some(Register::RDX),
        (Mnemonic::Mov, OpKind::Memory) => kept_argument(body, at, set) == Some(Register::RDX),
        (Mnemonic::Lea, OpKind::Memory) if set.memory_index() == Register::None => {
            return (code::argument_in(body, at, set.memory_base()) == Some(Register::RDX))
                .then(|| usize::try_from(set.memory_displacement64() as i64).ok())
                .flatten();
        }
        _ => false,
    };
    from_future.then_some(0)
}

/// The incoming argument a frame slot `load` (`mov reg, [rbp + slot]`, at
/// `body[index]`) reads back: the slot's last store before it, `mov [rbp +
/// slot], reg`, of a register holding that argument.
fn kept_argument(body: &[Instruction], index: usize, load: &Instruction) -> Option<Register> {
    let slot = code::displacement(load, Register::RBP)?;
    let (store, stored) = body[..index].iter().enumerate().rev().find(|(_, i)| {
        i.op_count() == 2 && i.op0_kind() == OpKind::Memory && code::displacement(i, Register::RBP) == Some(slot)
    })?;
    (stored.code() == Code::Mov_rm64_r64)
        .then(|| code::argument_in(body, store, stored.op1_register()))
        .flatten()
}

/// Whether the code writes `text` into memory a piece at a time, as Rust
/// spells a short literal it copies into a new `String` (since 2.0.101652
/// for the play's keys): `mov r64, imm64` and stores of it and of
/// immediates at offsets from one base register.
fn spells(body: &[Instruction], text: &[u8]) -> bool {
    const VOLATILE: [Register; 7] =
        [Register::RAX, Register::RCX, Register::RDX, Register::R8, Register::R9, Register::R10, Register::R11];
    let Some(&first) = text.first() else { return false };
    let mut info = InstructionInfoFactory::new();
    let mut values: HashMap<Register, u64> = HashMap::new();
    let mut written: HashMap<Register, HashMap<u64, u8>> = HashMap::new();
    for i in body {
        if i.mnemonic() == Mnemonic::Mov
            && i.op0_kind() == OpKind::Memory
            && i.memory_index() == Register::None
            && i.memory_base().is_gpr64()
        {
            let value = match i.op1_kind() {
                OpKind::Register => values.get(&i.op1_register().full_register()).copied(),
                OpKind::Immediate8 | OpKind::Immediate16 | OpKind::Immediate32 | OpKind::Immediate32to64 => {
                    Some(i.immediate(1))
                }
                _ => None,
            };
            let bytes = written.entry(i.memory_base()).or_default();
            let at = i.memory_displacement64();
            for k in 0..i.memory_size().size() as u64 {
                match value {
                    Some(value) => bytes.insert(at.wrapping_add(k), (value >> (8 * k.min(7))) as u8),
                    None => bytes.remove(&at.wrapping_add(k)),
                };
            }
            let spelled = |start: u64| {
                text.iter().enumerate().all(|(k, &byte)| bytes.get(&start.wrapping_add(k as u64)) == Some(&byte))
            };
            if bytes.iter().any(|(&start, &byte)| byte == first && spelled(start)) {
                return true;
            }
            continue;
        }
        if i.mnemonic() == Mnemonic::Call {
            for register in VOLATILE {
                values.remove(&register);
                written.remove(&register);
            }
            continue;
        }
        for used in info.info(i).used_registers() {
            if matches!(
                used.access(),
                OpAccess::Write | OpAccess::ReadWrite | OpAccess::CondWrite | OpAccess::ReadCondWrite
            ) {
                let register = used.register().full_register();
                values.remove(&register);
                written.remove(&register);
            }
        }
        match i.code() {
            Code::Mov_r64_imm64 => {
                values.insert(i.op0_register(), i.immediate64());
            }
            Code::Mov_r32_imm32 => {
                values.insert(i.op0_register().full_register(), i.immediate32() as u64);
            }
            _ => {}
        }
    }
    false
}

fn find(image: &Image) -> Vec<Site> {
    let found = find_polls(image);
    match found {
        Ok(polls) => (0..SLOTS)
            .map(|slot| Ok(polls[slot.min(polls.len() - 1)]))
            .collect(),
        Err(why) => vec![Err(why); SLOTS],
    }
}

/// The request poll of every function that sends a play with a position.
fn find_polls(image: &Image) -> Result<Vec<usize>, String> {
    let routes = image.find_data_all(&[PLAY_ROUTE]).pop().unwrap_or_default();
    let mut players: Vec<usize> = image
        .lea_references(&routes)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .filter(|&start| {
            code::loads_text(image, start, POSITION).is_some()
                || code::function(image, start).is_some_and(|body| spells(&body, POSITION))
        })
        .collect();
    players.sort_unstable();
    players.dedup();
    let mut polls = Vec::new();
    for player in players {
        let body = code::function(image, player).ok_or("a Spotify play function is unreadable")?;
        let mut targets: Vec<usize> = code::calls(&body).iter().map(|call| call.target).collect();
        targets.sort_unstable();
        targets.dedup();
        let found: Vec<usize> = targets
            .into_iter()
            .filter(|&target| {
                image.function(target).is_some_and(|(start, _)| start == target)
                    && code::function(image, target).is_some_and(|body| request_poll_layout(&body).is_some())
            })
            .collect();
        match found[..] {
            [poll] => polls.push(poll),
            _ => return Err(format!("a Spotify play at {player:#x} has {} request polls", found.len())),
        }
    }
    polls.sort_unstable();
    polls.dedup();
    match polls.len() {
        0 => Err("no Spotify play with a position was found".into()),
        1..=SLOTS => Ok(polls),
        count => Err(format!("{count} Spotify request polls, more than expected")),
    }
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for &site in sites {
        let body = code::function(image, site)
            .filter(|_| image.function(site).is_some_and(|(start, _)| start == site))
            .ok_or("a Spotify request poll is not a function entry")?;
        if request_poll_layout(&body).is_none() {
            return Err("a Spotify request poll changed".into());
        }
    }
    Ok(())
}

macro_rules! detours {
    ($($slot:literal),*) => {
        const DETOURS: [PollFn; SLOTS] = [$({
            unsafe extern "C" fn detour(out: *mut u8, future: *mut u8, cx: *mut c_void) -> *mut u8 {
                // SAFETY: Phoenix's own call, forwarded.
                unsafe { poll($slot, out, future, cx) }
            }
            detour
        }),*];
    };
}
detours!(0, 1, 2, 3);

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let mut hooked: Vec<(usize, usize, Layout)> = Vec::new();
    for (slot, &site) in sites.iter().enumerate() {
        let (original, layout) = match hooked.iter().find(|&&(done, ..)| done == site) {
            Some(&(_, original, layout)) => (original, layout),
            None => {
                // Read before hooking: the hook rewrites the function's first bytes.
                let layout = code::function(image, site)
                    .as_deref()
                    .and_then(request_poll_layout)
                    .ok_or("a Spotify request poll changed")?;
                // SAFETY: the caller guarantees nothing runs the function
                // yet; the detour has its signature.
                let original = unsafe { protoncord_hook::hook(image, site, protoncord_hook::Detour::of(DETOURS[slot]))? };
                hooked.push((site, original, layout));
                (original, layout)
            }
        };
        layout.store(slot);
        ORIGINALS[slot].store(original, Ordering::Release);
    }
    Ok(())
}

fn original(slot: usize) -> PollFn {
    // SAFETY: stored by `install` before the hook was live.
    unsafe { std::mem::transmute::<usize, PollFn>(ORIGINALS[slot].load(Ordering::Acquire)) }
}

/// The request's route (at `route` in the future), if it can be read.
fn route(future: *const u8, route: usize) -> Option<Vec<u8>> {
    let pointer = memory::read_usize(future as usize + route)?;
    let len = memory::read_usize(future as usize + route + 8)?;
    (len <= 512).then_some(())?;
    memory::read(pointer, len)
}

/// The `position_ms` in the request's body (at `body`), if it has one.
fn body_position(body: usize) -> Option<u64> {
    let [capacity, entries, count] = words(body, 3)?[..] else { return None };
    if capacity as u64 == NO_BODY || capacity >> 63 != 0 || count > capacity || count > 16 {
        return None;
    }
    (0..count).find_map(|index| {
        let entry = entries + index * ENTRY;
        let [_, key, key_len, tag, kind, value] = words(entry, 6)?[..] else { return None };
        (key_len == POSITION.len() && memory::read(key, key_len)? == POSITION).then_some(())?;
        (tag as u64 == NUMBER && kind == 0).then_some(value as u64)
    })
}

fn words(address: usize, count: usize) -> Option<Vec<usize>> {
    let bytes = memory::read(address, count * 8)?;
    Some(bytes.as_chunks::<8>().0.iter().map(|&word| usize::from_le_bytes(word)).collect())
}

fn table<T>(map: &Mutex<Option<HashMap<usize, T>>>) -> std::sync::MutexGuard<'_, Option<HashMap<usize, T>>> {
    map.lock().unwrap_or_else(PoisonError::into_inner)
}

fn log(message: &str) {
    crate::log("spotify", "INFO", message);
}

/// # Safety
/// `out`, `future` and `cx` are Phoenix's arguments to the poll in `slot`.
unsafe fn poll(slot: usize, out: *mut u8, future: *mut u8, cx: *mut c_void) -> *mut u8 {
    let original = original(slot);
    let key = future as usize;
    let layout = Layout::of(slot);
    // SAFETY: the state byte is inside the future Phoenix passed.
    let fresh = unsafe { future.add(layout.state).read() } == 0;
    if fresh {
        // A new request at this address: anything noted for it is stale.
        if let Some(plays) = table(&PLAYS).as_mut() {
            plays.remove(&key);
        }
        if let Some(seeks) = table(&SEEKS).as_mut() {
            seeks.remove(&key);
        }
        if crate::spotify::premium_enabled() {
            let _ = std::panic::catch_unwind(|| note_play(future, layout));
        }
    }
    // SAFETY: forwards Phoenix's call.
    unsafe { original(out, future, cx) };
    // SAFETY: the poll wrote at least the tag.
    let tag = unsafe { out.cast::<i32>().read() };
    if tag == PENDING {
        return out;
    }
    let seek = table(&SEEKS).as_mut().and_then(|seeks| seeks.remove(&key));
    if let Some(seek) = seek {
        // SAFETY: as below, restoring the play's result.
        unsafe { finish_seek(out, tag, &seek) };
        return out;
    }
    let play = table(&PLAYS).as_mut().and_then(|plays| plays.remove(&key));
    match play {
        Some(play) if tag == OK => {
            // SAFETY: Phoenix's arguments; the future has just finished.
            unsafe { start_seek(original, layout, out, future, cx, &play) }
        }
        Some(_) => log("Listen Along: Spotify refused the play, so no seek"),
        None => {}
    }
    out
}

fn note_play(future: *const u8, layout: Layout) {
    let Some(route) = route(future, layout.route) else { return };
    let Some(device) = route.strip_prefix(PLAY_PREFIX) else { return };
    let Some(position_ms) = body_position(future as usize + layout.body) else {
        log("Listen Along: a play's position could not be read");
        return;
    };
    let Ok(device) = String::from_utf8(device.to_vec()) else { return };
    if !device.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return;
    }
    let play = Play { position_ms, since: Instant::now(), device };
    table(&PLAYS).get_or_insert_default().insert(future as usize, play);
}

/// Sends a seek to where the play should be, in the play's finished future.
///
/// # Safety
/// The future has just returned `Ok` from its poll, `original`, which wrote
/// `out`.
unsafe fn start_seek(original: PollFn, layout: Layout, out: *mut u8, future: *mut u8, cx: *mut c_void, play: &Play) {
    let elapsed = u64::try_from(play.since.elapsed().as_millis()).unwrap_or(u64::MAX);
    let position = play.position_ms.saturating_add(elapsed);
    if position < MIN_SEEK_MS {
        return;
    }
    let mut route = format!("/me/player/seek?position_ms={position}");
    if !play.device.is_empty() {
        route.push_str("&device_id=");
        route.push_str(&play.device);
    }
    let route = route
        .into_bytes()
        .into_boxed_slice();
    let mut result = [0u8; OUTPUT];
    // SAFETY: the poll wrote its whole output.
    unsafe { std::ptr::copy_nonoverlapping(out, result.as_mut_ptr(), OUTPUT) };
    // The finished future keeps its fixed parts and client; give it no
    // body and the seek's route, and start it again. Seek, like play, is a
    // PUT.
    // SAFETY: fields of the future, which has finished and holds nothing.
    unsafe {
        future.add(layout.body).cast::<u64>().write(NO_BODY);
        future.add(layout.route).cast::<usize>().write(route.as_ptr() as usize);
        future.add(layout.route + 8).cast::<usize>().write(route.len());
        future.add(layout.state).write(0);
    }
    log(&format!(
        "Listen Along: Spotify started the track; seeking to {}.{:03} s",
        position / 1000,
        position % 1000
    ));
    let seek = Seek { _route: route, play: result };
    // SAFETY: the future is a fresh request now.
    unsafe { original(out, future, cx) };
    // SAFETY: the poll wrote at least the tag.
    let tag = unsafe { out.cast::<i32>().read() };
    if tag == PENDING {
        table(&SEEKS).get_or_insert_default().insert(future as usize, seek);
    } else {
        // SAFETY: restores the play's result into Phoenix's output.
        unsafe { finish_seek(out, tag, &seek) };
    }
}

/// Logs the seek's result and gives Phoenix the play's.
///
/// # Safety
/// `out` is the poll's output, `OUTPUT` bytes.
unsafe fn finish_seek(out: *mut u8, tag: i32, seek: &Seek) {
    // An error is left as it is rather than dropped with code of Phoenix's
    // that is not located; it is small and rare.
    log(if tag == OK {
        "Listen Along: Spotify took the seek"
    } else {
        "Listen Along: Spotify refused the seek"
    });
    // SAFETY: the caller's guarantee.
    unsafe { std::ptr::copy_nonoverlapping(seek.play.as_ptr(), out, OUTPUT) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The installed Phoenix has a request poll for every play with a
    /// position, and each can be hooked. Opened offline, nothing runs.
    #[test]
    fn finds_and_hooks_the_installed_request_polls() {
        let Some(path) = std::env::var_os("PROTONCORD_PHOENIX")
            .map(std::path::PathBuf::from)
            .or_else(protoncord_hook::location::installed)
            .filter(|path| path.is_file())
        else {
            return;
        };
        let image = Image::open(&path, None).unwrap();
        let polls = find_polls(&image).unwrap();
        for &poll in &polls {
            let layout = code::function(&image, poll).as_deref().and_then(request_poll_layout);
            eprintln!("request poll {:x}: {layout:x?}", poll - image.base());
        }
        let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap();
        assert_eq!(sites.len(), SLOTS);
        check(&image, &sites).unwrap();
        // SAFETY: the image is an offline copy; nothing runs it.
        unsafe { install(&image, &sites).unwrap() };
    }
}
