//! The account-panel quest bar can be hidden locally by a plugin.

mod service;
mod tile;
pub(crate) use service::{View, ViewAction, configure, notify, publish, request, revoke, sound_file};
pub(crate) use tile::{ANCHOR as TILE_ANCHOR, TWEAK as TILE_TWEAK};

use crate::{code, settings, sites::Site, window};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::BTreeSet,
    ffi::c_void,
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) const ANCHOR: &[u8] = b"quest-bar-visibility";
pub(crate) const BOUNTY_ANCHOR: &[u8] = b"quest-bar-bounty-visibility";
pub(crate) const HOME_ANCHOR: &[u8] = b"QUESTS_ALL_QUESTS_HEADING";
/// Loaded by Quest Home's renderer and not by the quest list it also
/// draws, which loads the heading too.
const HOME_TABS: &[u8] = b"quest-home-tabs";
/// Eight pushes, then a frame large enough for `__chkstk`. Its size changes
/// between builds (Quest Home 0x1618 bytes in 2208, 0x18A8 in 2498; the bar
/// 0x2C68 and 0x2948).
const PROLOGUE: Pattern = Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 B8 ?? ?? 00 00 E8");
/// Eight pushes and a smaller frame (0x7D8 bytes in 2208, 0x7E8 in 2498).
const BOUNTY_PROLOGUE: Pattern =
    Pattern::new("55 41 57 41 56 41 55 41 54 56 57 53 48 81 EC ?? ?? 00 00");

type Render = unsafe extern "C" fn(
    *mut settings::RawAnyElement,
    *mut c_void,
    *mut c_void,
    *mut c_void,
) -> *mut settings::RawAnyElement;
static ORIGINAL: OnceLock<Render> = OnceLock::new();
static BOUNTY: OnceLock<Render> = OnceLock::new();
static HOME: OnceLock<Render> = OnceLock::new();
static HIDDEN: AtomicBool = AtomicBool::new(false);
static OWNERS: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

pub(crate) fn find(anchors: &settings::Anchors, anchor: &[u8]) -> Site {
    let candidates = anchors.functions_loading(anchor);
    match candidates.as_slice() {
        [site] => Ok(*site),
        _ => Err("quest bar renderer was not found uniquely".into()),
    }
}

pub(crate) struct Plan {
    bar: usize,
    bounty: usize,
    home: usize,
}

pub(crate) fn plan(image: &Image, site: &Site, bounty: &Site, home: &Site) -> Result<Plan, String> {
    let site = site.clone()?;
    let bounty = bounty.clone()?;
    let home = home.clone()?;
    if !image
        .read(site, PROLOGUE.span())
        .is_some_and(|bytes| PROLOGUE.matches(bytes))
        || code::loads_text(image, site, ANCHOR).is_none()
        || code::loads_text(image, site, b"quest-bar-visibility").is_none()
    {
        return Err("quest bar renderer changed".into());
    }
    if !image
        .read(bounty, BOUNTY_PROLOGUE.span())
        .is_some_and(|bytes| BOUNTY_PROLOGUE.matches(bytes))
        || code::loads_text(image, bounty, BOUNTY_ANCHOR).is_none()
    {
        return Err("bounty quest bar renderer changed".into());
    }
    if !is_home(image, home) {
        return Err("Quest Home renderer changed".into());
    }
    Ok(Plan {
        bar: site,
        bounty,
        home,
    })
}

fn is_home(image: &Image, site: usize) -> bool {
    image
        .read(site, PROLOGUE.span())
        .is_some_and(|bytes| PROLOGUE.matches(bytes))
        && code::loads_text(image, site, HOME_ANCHOR).is_some()
        && code::loads_text(image, site, HOME_TABS).is_some()
}

pub(crate) fn find_home(anchors: &settings::Anchors) -> Site {
    let found: Vec<usize> = anchors
        .functions_loading(HOME_ANCHOR)
        .into_iter()
        .filter(|&site| is_home(anchors.image, site))
        .collect();
    match found[..] {
        [site] => Ok(site),
        _ => Err("Quest Home renderer is unavailable".into()),
    }
}

pub(crate) unsafe fn install(image: &Image, plan: Plan) -> Result<(), String> {
    // SAFETY: the plan checked the two four-argument quest bar builders.
    unsafe {
        let original = protoncord_hook::hook(image, plan.bar, protoncord_hook::detour!(render, 4))?;
        let _ = ORIGINAL.set(std::mem::transmute::<usize, Render>(original));
        let original =
            protoncord_hook::hook(image, plan.bounty, protoncord_hook::detour!(render_bounty, 4))?;
        let _ = BOUNTY.set(std::mem::transmute::<usize, Render>(original));
        let original = protoncord_hook::hook(image, plan.home, protoncord_hook::detour!(render_home, 4))?;
        let _ = HOME.set(std::mem::transmute::<usize, Render>(original));
    }
    Ok(())
}

pub(crate) fn set_hidden(owner: u64, hidden: bool) {
    let mut owners = OWNERS.lock().unwrap_or_else(PoisonError::into_inner);
    if hidden {
        owners.insert(owner);
    } else {
        owners.remove(&owner);
    }
    let hidden = !owners.is_empty();
    let changed = HIDDEN.swap(hidden, Ordering::AcqRel) != hidden;
    drop(owners);
    if changed {
        window::refresh();
    }
}

unsafe extern "C" fn render(
    out: *mut settings::RawAnyElement,
    state: *mut c_void,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut settings::RawAnyElement {
    if hide(out) {
        return out;
    }
    unsafe { ORIGINAL.get().expect("quest bar original")(out, state, window, context) }
}

unsafe extern "C" fn render_bounty(
    out: *mut settings::RawAnyElement,
    state: *mut c_void,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut settings::RawAnyElement {
    if hide(out) {
        return out;
    }
    unsafe { BOUNTY.get().expect("bounty quest bar original")(out, state, window, context) }
}

fn hide(out: *mut settings::RawAnyElement) -> bool {
    HIDDEN.load(Ordering::Acquire)
        && std::panic::catch_unwind(|| settings::empty_element(out)).unwrap_or(false)
}

unsafe extern "C" fn render_home(
    out: *mut settings::RawAnyElement,
    state: *mut c_void,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut settings::RawAnyElement {
    if std::panic::catch_unwind(|| service::render_home(out.cast())).unwrap_or(false) {
        return out;
    }
    unsafe { HOME.get().expect("Quest Home original")(out, state, window, context) }
}
