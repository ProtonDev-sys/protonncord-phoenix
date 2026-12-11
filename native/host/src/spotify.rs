//! Phoenix's Spotify integration, adjusted by a plugin through
//! `protoncord.spotify`: the linked account can be treated as Premium so
//! Listen Along is offered, and voice no longer pauses Spotify.
//!
//! Both hooks are installed at startup and pass straight through until a
//! plugin sets a flag, so turning the plugin on or off needs no restart.

use crate::settings;
use crate::sites::Site;
use crate::code::Value;
use iced_x86::{Code, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use protoncord_phoenix_api::{SPOTIFY_NO_AUTO_PAUSE, SPOTIFY_PREMIUM};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicU8, AtomicU32, Ordering},
    },
};

/// Logged by the routine that pauses Spotify while you talk: it records the
/// analytics event, shows the "paused while transmitting" notice and starts
/// the `/me/player/pause` request.
pub(crate) const AUTO_PAUSE_ANCHOR: &[u8] = b"spotify: playback auto paused";
/// The Spotify `Account` serializer's name followed by its first field name.
pub(crate) const ACCOUNT_ANCHOR: &[u8] = b"Accountconnected";
/// The `premium` field's name.
const PREMIUM_FIELD: &[u8] = b"premium";
/// `mov r8, [reg]; mov [reg + disp32], r8`: storing the account's
/// `premium: Option<bool>` from the value the update was handed. The bytes
/// only narrow the search; each match is decoded and checked.
const PREMIUM_STORE: Pattern = Pattern::new("8A ?? 88 ?? ?? ?? 00 00");

type AutoPauseFn = unsafe extern "C" fn(*mut c_void);
/// 2208: `(state, args, extra)` where `args` holds the account key, a
/// pointer to the new `premium` value, and the device list.
type BlockFn = unsafe extern "C" fn(*mut c_void, *const [usize; 5], usize);
/// 2498: `(state, devices, device_count, args, extra)` where `args` holds
/// the account key and a pointer to the new `premium` value.
type SplitFn = unsafe extern "C" fn(*mut c_void, usize, usize, *const [usize; 3], usize);
/// 2.0.100863: `(out, state, devices, device_count, args, extra) -> out`
/// where `args` is passed in the fifth argument slot on the stack.
type Stack5Fn =
    unsafe extern "C" fn(*mut c_void, usize, usize, usize, *const [usize; 3], usize) -> *mut c_void;

/// Which argument the premium update takes its argument block in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// The second; the block ends with the devices.
    Block,
    /// The fourth; the devices come before it.
    Split,
    /// The fifth (stack slot `[rsp_entry + 0x28]`), with sret in `rcx`.
    Stack5,
}

static AUTO_PAUSE: OnceLock<AutoPauseFn> = OnceLock::new();
static BLOCK: OnceLock<BlockFn> = OnceLock::new();
static SPLIT: OnceLock<SplitFn> = OnceLock::new();
static STACK5: OnceLock<Stack5Fn> = OnceLock::new();
/// The union of every plugin's flags.
static FLAGS: AtomicU32 = AtomicU32::new(0);
static OWNERS: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());
/// `Some(true)` as Phoenix's `Option<bool>`.
static PREMIUM_TRUE: u8 = 1;
/// The last premium value and override logged, packed; 0xff before any.
static LAST_SEEN: AtomicU8 = AtomicU8::new(0xff);

pub(crate) struct Sites {
    pub(crate) auto_pause: Site,
    pub(crate) premium: Site,
}

/// The `premium` field's offset in `Account`, read from its serializer.
fn premium_offset(anchors: &settings::Anchors) -> Result<u32, String> {
    let image = anchors.image;
    let candidates = anchors.functions_loading(ACCOUNT_ANCHOR);
    if candidates.is_empty() {
        return Err("Spotify account serializer was not found uniquely".into());
    }
    // Each field is written as `lea r9, [account + offset]`, `lea rdx,
    // [name]`, the name's length in r8, then a call. The name is stored with
    // the next one after it ("premiumDevice…" in 2208, "premiumexpires_at…"
    // in 2498, "premiumdevices…" in 2.0.100863), so its length tells it apart.
    // Checking all candidates loading `ACCOUNT_ANCHOR` distinguishes `Serialize`
    // from `Deserialize` when both share the concatenated field-names literal.
    let mut offsets: Vec<u64> = Vec::new();
    for serializer in candidates {
        let Some(body) = crate::code::function(image, serializer) else {
            continue;
        };
        offsets.extend(
            crate::code::calls(&body)
                .into_iter()
                .filter(|call| {
                    call.args[2] == Value::Immediate(PREMIUM_FIELD.len() as u64)
                        && matches!(call.args[1], Value::Static(name)
                            if image.read(name, PREMIUM_FIELD.len()) == Some(PREMIUM_FIELD))
                })
                .filter_map(|call| {
                    let index = body.iter().position(|i| i.ip() as usize == call.at)?;
                    body[index.saturating_sub(6)..index]
                        .iter()
                        .rev()
                        .find(|i| i.code() == Code::Lea_r64_m && i.op0_register() == Register::R9)
                        .filter(|i| !i.is_ip_rel_memory_operand() && i.memory_index() == Register::None)
                        .map(|i| i.memory_displacement64())
                }),
        );
    }
    let [offset] = offsets[..] else {
        return Err("Spotify account serializer does not write premium".into());
    };
    u32::try_from(offset)
        .ok()
        .filter(|offset| (0x10..0x1000).contains(offset))
        .ok_or_else(|| format!("premium field offset {offset:#x} is implausible"))
}

pub(crate) fn find(anchors: &settings::Anchors) -> Sites {
    let image = anchors.image;
    let auto_pause = match anchors.functions_loading(AUTO_PAUSE_ANCHOR)[..] {
        [site] => Ok(site),
        _ => Err("Spotify auto-pause was not found uniquely".into()),
    };
    let premium = match premium_offset(anchors) {
        Ok(offset) => {
            crate::knowledge::remember(PREMIUM_OFFSET, offset.into());
            premium_update_storing(image, offset)
        }
        // 2.0.101321 has no account serializer. The account's updates are
        // still there, alike but for the field each stores; the one storing
        // where `premium` was is the premium update.
        Err(why) => {
            let updates: Vec<(usize, u64)> = premium_updates(image)
                .into_iter()
                .map(|(function, offset)| (function, offset.into()))
                .collect();
            crate::knowledge::pick(PREMIUM_OFFSET, &KNOWN_PREMIUM_OFFSETS, &updates)
                .ok_or_else(|| format!("{why}, and no account update stores where premium was"))
        }
    };
    Sites {
        auto_pause,
        premium,
    }
}

/// What [`crate::knowledge`] keeps the `premium` field's offset as.
const PREMIUM_OFFSET: &str = "spotify.account.premium";
/// Where `premium` is in `Account` in the builds this was made against
/// (2.0.100863, and still 2.0.101321).
const KNOWN_PREMIUM_OFFSETS: [u64; 1] = [0x182];

/// Every function shaped as a premium update ([`premium_store`]), with the
/// offset it stores to.
fn premium_updates(image: &Image) -> Vec<(usize, u32)> {
    let mut functions: Vec<usize> = image
        .scan(PREMIUM_STORE)
        .into_iter()
        .filter_map(|site| image.function(site).map(|(start, _)| start))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    functions
        .into_iter()
        .filter_map(|function| premium_store(image, function).map(|(_, offset)| (function, offset)))
        .collect()
}

/// The one premium update storing to `offset`.
fn premium_update_storing(image: &Image, offset: u32) -> Site {
    let needle = offset.to_le_bytes();
    let mut functions: Vec<usize> = image
        .find_code_bytes(&needle)
        .into_iter()
        .filter_map(|at| at.checked_sub(4))
        .filter(|&site| {
            image
                .read(site, PREMIUM_STORE.span())
                .is_some_and(|bytes| PREMIUM_STORE.matches(bytes))
        })
        .filter_map(|site| image.function(site).map(|(start, _)| start))
        .filter(|&start| premium_store(image, start).is_some_and(|(_, stored)| stored == offset))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    match functions[..] {
        [site] => Ok(site),
        [] => Err("Spotify premium update was not found".into()),
        _ => Err("Spotify premium update had several candidates".into()),
    }
}

pub(crate) struct Plan {
    auto_pause: usize,
    premium: usize,
    shape: Shape,
}

/// The function's one store of a byte read through a pointer, `mov r8,
/// [pointer]; mov [account + offset], r8`, where the pointer is the third
/// word of an argument block passed as the second or fourth argument.
/// Returns that shape and the offset stored to.
fn premium_store(image: &Image, function: usize) -> Option<(Shape, u32)> {
    let body = crate::code::function(image, function)?;
    let mut stores = body.windows(2).enumerate().filter_map(|(index, pair)| {
        let [load, store] = pair else { return None };
        if load.code() != Code::Mov_r8_rm8
            || load.memory_index() != Register::None
            || load.memory_displacement64() != 0
            || store.code() != Code::Mov_rm8_r8
            || store.op1_register() != load.op0_register()
            || store.memory_index() != Register::None
            || matches!(store.memory_base(), Register::RSP | Register::RBP | Register::RIP)
        {
            return None;
        }
        let offset = u32::try_from(store.memory_displacement64()).ok()?;
        // The last write to the pointer is `mov pointer, [block + 0x10]`.
        let pointer = load.memory_base();
        let (at, fetch) = body[..index]
            .iter()
            .enumerate()
            .rev()
            .find(|(_, i)| i.op_count() > 0 && i.op0_kind() == OpKind::Register && i.op0_register() == pointer)?;
        if fetch.code() != Code::Mov_r64_rm64
            || fetch.memory_index() != Register::None
            || fetch.memory_displacement64() != 0x10
        {
            return None;
        }
        let shape = match crate::code::argument_in(&body, at, fetch.memory_base()) {
            Some(Register::RDX) => Shape::Block,
            Some(Register::R9) => Shape::Split,
            Some(_) => return None,
            None => {
                // In 2.0.100863 the argument block is passed as the 5th argument
                // on the stack (`[rsp_entry + 0x28]`), loaded into a register via
                // `mov reg, [rbp + disp]` after pushes + `sub rsp, frame` + `lea rbp, [rsp + bias]`.
                let base_write = crate::code::last_write(&body, at, fetch.memory_base())?;
                let load_arg = &body[base_write];
                if load_arg.code() != Code::Mov_r64_rm64
                    || load_arg.op1_kind() != OpKind::Memory
                    || load_arg.memory_index() != Register::None
                    || load_arg.memory_base() != Register::RBP
                {
                    return None;
                }
                let expected_disp = fifth_arg_rbp_disp(&body)?;
                if load_arg.memory_displacement64() != expected_disp {
                    return None;
                }
                Shape::Stack5
            }
        };
        Some((shape, offset))
    });
    let store = stores.next()?;
    stores.next().is_none().then_some(store)
}

pub(crate) fn plan(image: &Image, auto_pause: &Site, premium: &Site) -> Result<Plan, String> {
    let auto_pause = auto_pause.clone()?;
    let premium = premium.clone()?;
    if image.function(auto_pause).map(|(start, _)| start) != Some(auto_pause)
        || crate::code::loads_text(image, auto_pause, AUTO_PAUSE_ANCHOR).is_none()
    {
        return Err("Spotify auto-pause changed".into());
    }
    let Some((shape, _)) = premium_store(image, premium)
        .filter(|_| image.function(premium).map(|(start, _)| start) == Some(premium))
    else {
        return Err("Spotify premium update changed".into());
    };
    Ok(Plan {
        auto_pause,
        premium,
        shape,
    })
}

/// # Safety
/// Must be called before Phoenix's entry point while no thread runs these functions.
pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: the plan checked both functions' identity; the detours keep
    // their signatures.
    unsafe {
        let original = protoncord_hook::hook(
            image,
            plan.auto_pause,
            protoncord_hook::detour!(auto_pause_detour, 1),
        )?;
        let _ = AUTO_PAUSE.set(std::mem::transmute::<usize, AutoPauseFn>(original));
        match plan.shape {
            Shape::Block => {
                let original =
                    protoncord_hook::hook(image, plan.premium, protoncord_hook::detour!(block_detour, 3))?;
                let _ = BLOCK.set(std::mem::transmute::<usize, BlockFn>(original));
            }
            Shape::Split => {
                let original =
                    protoncord_hook::hook(image, plan.premium, protoncord_hook::detour!(split_detour, 5))?;
                let _ = SPLIT.set(std::mem::transmute::<usize, SplitFn>(original));
            }
            Shape::Stack5 => {
                let original = protoncord_hook::hook(
                    image,
                    plan.premium,
                    protoncord_hook::detour!(stack5_detour, 6),
                )?;
                let _ = STACK5.set(std::mem::transmute::<usize, Stack5Fn>(original));
            }
        }
    }
    Ok(())
}

/// Replaces `owner`'s flags.
pub(crate) fn configure(owner: u64, flags: u32) {
    let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
    if flags == 0 {
        owners.remove(&owner);
    } else {
        owners.insert(owner, flags);
    }
    FLAGS.store(
        owners.values().fold(0, |all, flags| all | flags),
        Ordering::Release,
    );
}

pub(crate) fn revoke(owner: u64) {
    configure(owner, 0);
}

fn enabled(flag: u32) -> bool {
    FLAGS.load(Ordering::Acquire) & flag != 0
}

/// Whether a plugin has the linked account treated as Premium.
pub(crate) fn premium_enabled() -> bool {
    enabled(SPOTIFY_PREMIUM)
}

unsafe extern "C" fn auto_pause_detour(this: *mut c_void) {
    if enabled(SPOTIFY_NO_AUTO_PAUSE) {
        return;
    }
    // SAFETY: forwards Phoenix's own call.
    unsafe { AUTO_PAUSE.get().expect("Spotify auto-pause original")(this) }
}

/// Logs the value Phoenix is storing, once per change, and says whether to
/// store Premium instead.
fn store_premium(stored: *const u8) -> bool {
    let value = if stored.is_null() {
        2
    } else {
        // SAFETY: Phoenix's pointer to the `Option<bool>` it is storing.
        unsafe { stored.read() }
    };
    // Once per change: Phoenix refreshes on every Spotify device event.
    let seen = value | u8::from(enabled(SPOTIFY_PREMIUM)) << 4;
    if LAST_SEEN.swap(seen, Ordering::Relaxed) != seen {
        crate::log(
            "spotify",
            "INFO",
            &format!(
                "Spotify account refreshed (premium {}{})",
                match value {
                    0 => "no",
                    1 => "yes",
                    _ => "unknown",
                },
                if enabled(SPOTIFY_PREMIUM) {
                    ", stored as yes"
                } else {
                    ""
                }
            ),
        );
    }
    enabled(SPOTIFY_PREMIUM)
}

// The update only reads its argument block, so a copy whose premium value
// points at `Some(true)` stores Premium and leaves the rest unchanged.

unsafe extern "C" fn block_detour(state: *mut c_void, args: *const [usize; 5], extra: usize) {
    let original = *BLOCK.get().expect("Spotify premium original");
    // SAFETY: `args` is Phoenix's argument block for this call and `args[2]`
    // points at the value being stored.
    if args.is_null() || !store_premium(unsafe { (*args)[2] } as *const u8) {
        return unsafe { original(state, args, extra) };
    }
    let mut copy = unsafe { args.read() };
    copy[2] = (&raw const PREMIUM_TRUE) as usize;
    // SAFETY: as above, with the same layout and lifetimes.
    unsafe { original(state, &raw const copy, extra) }
}

unsafe extern "C" fn split_detour(
    state: *mut c_void,
    devices: usize,
    count: usize,
    args: *const [usize; 3],
    extra: usize,
) {
    let original = *SPLIT.get().expect("Spotify premium original");
    // SAFETY: as in `block_detour`.
    if args.is_null() || !store_premium(unsafe { (*args)[2] } as *const u8) {
        return unsafe { original(state, devices, count, args, extra) };
    }
    let mut copy = unsafe { args.read() };
    copy[2] = (&raw const PREMIUM_TRUE) as usize;
    // SAFETY: as above.
    unsafe { original(state, devices, count, &raw const copy, extra) }
}

/// Computes the `rbp`-relative displacement of the 5th Win64 argument (`[rsp_entry + 0x28]`)
/// from a standard prologue (`push...; sub rsp, frame; lea rbp, [rsp + bias]`).
fn fifth_arg_rbp_disp(body: &[iced_x86::Instruction]) -> Option<u64> {
    let mut pushes = 0u64;
    let mut frame = None;
    let mut bias = None;
    for ins in body.iter().take(16) {
        if ins.mnemonic() == iced_x86::Mnemonic::Push && frame.is_none() {
            pushes += 1;
        } else if ins.mnemonic() == iced_x86::Mnemonic::Sub
            && ins.op0_register() == Register::RSP
            && frame.is_none()
        {
            frame = ins.try_immediate(1).ok();
        } else if ins.code() == Code::Lea_r64_m
            && ins.op0_register() == Register::RBP
            && ins.memory_base() == Register::RSP
        {
            bias = Some(ins.memory_displacement64());
            break;
        }
    }
    let frame = frame?;
    let bias = bias?;
    Some(frame.checked_sub(bias)? + pushes * 8 + 0x28)
}

unsafe extern "C" fn stack5_detour(
    out: *mut c_void,
    a2: usize,
    a3: usize,
    a4: usize,
    args: *const [usize; 3],
    a6: usize,
) -> *mut c_void {
    let original = *STACK5.get().expect("Spotify premium original");
    // SAFETY: as in `block_detour`.
    if args.is_null() || !store_premium(unsafe { (*args)[2] } as *const u8) {
        return unsafe { original(out, a2, a3, a4, args, a6) };
    }
    let mut copy = unsafe { args.read() };
    copy[2] = (&raw const PREMIUM_TRUE) as usize;
    // SAFETY: as above.
    unsafe { original(out, a2, a3, a4, &raw const copy, a6) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The premium update is found from the account serializer where a build
    /// has one, and from what earlier builds showed where it has not.
    #[test]
    fn finds_the_premium_update_on_every_windows_build() {
        for path in crate::windows_builds() {
            let image = Image::open(&path, None).unwrap();
            let ui = crate::startup::UiFeatures { messaging: true, translation: true, theme: true };
            let anchors = settings::Anchors::new(&image, ui);
            let sites = find(&anchors);
            let plan = plan(&image, &sites.auto_pause, &sites.premium)
                .unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            let (_, offset) = premium_store(&image, plan.premium).unwrap();
            eprintln!("{}: premium at {offset:#x}, {:?}", path.display(), plan.shape);
        }
    }
}
