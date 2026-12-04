//! Phoenix's Spotify integration, adjusted by a plugin through
//! `protoncord.spotify`: the linked account can be treated as Premium so
//! Listen Along is offered, and voice no longer pauses Spotify.
//!
//! Both hooks are installed at startup and pass straight through until a
//! plugin sets a flag, so turning the plugin on or off needs no restart.

use crate::settings;
use crate::sites::Site;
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
/// The Spotify `Account` serializer's name followed by its field names.
pub(crate) const ACCOUNT_ANCHOR: &[u8] = b"Accountconnecteddevicesplayershow_activity";
/// The `premium` field name, followed by the next struct's.
pub(crate) const PREMIUM_ANCHOR: &[u8] = b"premiumDeviceis_activeis_private_session";

/// `lea r9, [r14 + disp32]`: the serializer passing a field's address.
const FIELD_ADDRESS: Pattern = Pattern::new("4D 8D 8E ?? ?? ?? ??");
/// `mov cl, [r15]; mov [rax + disp32], cl`: storing the account's
/// `premium: Option<bool>` from the value the closure was handed.
const PREMIUM_STORE: Pattern = Pattern::new("41 8A 0F 88 88 ?? ?? 00 00");

type AutoPauseFn = unsafe extern "C" fn(*mut c_void);
/// `(state, args, extra)` where `args` holds the account key, a pointer to
/// the new `premium` value, and the device list.
type PremiumFn = unsafe extern "C" fn(*mut c_void, *const [usize; 5], usize);

static AUTO_PAUSE: OnceLock<AutoPauseFn> = OnceLock::new();
static PREMIUM: OnceLock<PremiumFn> = OnceLock::new();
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
    let [serializer] = anchors.functions_loading(ACCOUNT_ANCHOR)[..] else {
        return Err("Spotify account serializer was not found uniquely".into());
    };
    let (start, end) = image
        .function(serializer)
        .ok_or("Spotify account serializer is missing")?;
    let field = anchors
        .load_site(serializer, PREMIUM_ANCHOR)
        .filter(|site| (start..end).contains(site))
        .ok_or("Spotify account serializer does not write premium")?;
    // The field's address is passed just before its name.
    let window = field
        .checked_sub(0x20)
        .ok_or("premium field is out of range")?;
    let code = image
        .read(window, field - window)
        .ok_or("premium field is unreadable")?;
    let at = FIELD_ADDRESS
        .find_in(code)
        .last()
        .copied()
        .ok_or("premium field address was not found")?;
    let offset = u32::from_le_bytes(code[at + 3..at + 7].try_into().unwrap());
    (0x10..0x1000)
        .contains(&offset)
        .then_some(offset)
        .ok_or_else(|| format!("premium field offset {offset:#x} is implausible"))
}

pub(crate) fn find(anchors: &settings::Anchors) -> Sites {
    let image = anchors.image;
    let auto_pause = match anchors.functions_loading(AUTO_PAUSE_ANCHOR)[..] {
        [site] => Ok(site),
        _ => Err("Spotify auto-pause was not found uniquely".into()),
    };
    let premium = premium_offset(anchors).and_then(|offset| {
        let mut functions: Vec<usize> = image
            .scan(PREMIUM_STORE)
            .into_iter()
            .filter(|&site| {
                image
                    .read(site + 5, 4)
                    .is_some_and(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()) == offset)
            })
            .filter_map(|site| image.function(site).map(|(start, _)| start))
            .collect();
        functions.sort_unstable();
        functions.dedup();
        match functions[..] {
            [site] => Ok(site),
            [] => Err("Spotify premium update was not found".into()),
            _ => Err("Spotify premium update had several candidates".into()),
        }
    });
    Sites {
        auto_pause,
        premium,
    }
}

pub(crate) struct Plan {
    auto_pause: usize,
    premium: usize,
}

pub(crate) fn plan(image: &Image, auto_pause: &Site, premium: &Site) -> Result<Plan, String> {
    let auto_pause = auto_pause.clone()?;
    let premium = premium.clone()?;
    if image.function(auto_pause).map(|(start, _)| start) != Some(auto_pause)
        || crate::code::loads_text(image, auto_pause, AUTO_PAUSE_ANCHOR).is_none()
    {
        return Err("Spotify auto-pause changed".into());
    }
    let (start, end) = image
        .function(premium)
        .ok_or("Spotify premium update is missing")?;
    let body = image
        .read(start, end - start)
        .ok_or("Spotify premium update is unreadable")?;
    if start != premium || PREMIUM_STORE.find_in(body).len() != 1 {
        return Err("Spotify premium update changed".into());
    }
    Ok(Plan {
        auto_pause,
        premium,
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
            auto_pause_detour as *const () as usize,
        )?;
        let _ = AUTO_PAUSE.set(std::mem::transmute::<usize, AutoPauseFn>(original));
        let original =
            protoncord_hook::hook(image, plan.premium, premium_detour as *const () as usize)?;
        let _ = PREMIUM.set(std::mem::transmute::<usize, PremiumFn>(original));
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

unsafe extern "C" fn auto_pause_detour(this: *mut c_void) {
    if enabled(SPOTIFY_NO_AUTO_PAUSE) {
        return;
    }
    // SAFETY: forwards Phoenix's own call.
    unsafe { AUTO_PAUSE.get().expect("Spotify auto-pause original")(this) }
}

unsafe extern "C" fn premium_detour(state: *mut c_void, args: *const [usize; 5], extra: usize) {
    let original = *PREMIUM.get().expect("Spotify premium original");
    if !args.is_null() {
        // SAFETY: `args[2]` points at the `Option<bool>` Phoenix is storing.
        let stored = unsafe { (*args)[2] as *const u8 }.cast::<u8>();
        let value = if stored.is_null() {
            2
        } else {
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
    }
    if !enabled(SPOTIFY_PREMIUM) || args.is_null() {
        // SAFETY: forwards Phoenix's own call.
        return unsafe { original(state, args, extra) };
    }
    // The update only reads its arguments, so a copy with the premium value
    // pointing at `Some(true)` stores Premium and leaves the rest unchanged.
    // SAFETY: `args` is Phoenix's argument block for this call.
    let mut copy = unsafe { args.read() };
    copy[2] = (&raw const PREMIUM_TRUE) as usize;
    // SAFETY: as above, with the same layout and lifetimes.
    unsafe { original(state, &raw const copy, extra) }
}
