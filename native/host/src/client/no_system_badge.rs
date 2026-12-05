//! `no-system-badge`: no unread badge on Discord's taskbar button, as
//! Equicord's NoSystemBadge does.
//!
//! Phoenix shows unread mentions as an overlay icon on its taskbar button,
//! through the shell's `ITaskbarList3`, which one function creates (it
//! loads `CLSID_TaskbarList`). Of that function's callers, one sets the
//! overlay through a small wrapper of `SetOverlayIcon`, vtable slot 18
//! (`mov reg, [vtable + 0x90]`): `fn(&ITaskbarList3, hwnd, hicon,
//! description)`. While a plugin asks, the wrapper is given no icon, which
//! takes the overlay off. Turned off, the badge comes back with Phoenix's
//! next change to it.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicU8, AtomicUsize, Ordering},
};

/// `CLSID_TaskbarList`, {56FDF344-FD6D-11d0-958A-006097C9A090}, as laid out
/// in memory.
const CLSID_TASKBAR_LIST: [u8; 16] =
    [0x44, 0xf3, 0xfd, 0x56, 0x6d, 0xfd, 0xd0, 0x11, 0x95, 0x8a, 0x00, 0x60, 0x97, 0xc9, 0xa0, 0x90];
/// `ITaskbarList3::SetOverlayIcon`'s offset in the vtable.
const SET_OVERLAY_ICON: u32 = 0x90;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "No taskbar badge",
    sites: &["set_overlay_icon"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_NO_SYSTEM_BADGE,
    feature: "client.no-system-badge",
    permission: "discord:notifications",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

/// 1 while a plugin asks.
static ON: AtomicU8 = AtomicU8::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The functions that contain a call to one of `targets`.
fn callers(image: &Image, targets: &[usize]) -> BTreeSet<usize> {
    image.call_references(targets).into_iter().filter_map(|(_, site)| image.function(site)).map(|(start, _)| start).collect()
}

/// The targets of the direct calls in the function at `start`.
fn calls_in(image: &Image, start: usize) -> BTreeSet<usize> {
    let Some(code) = image.function_code(start) else {
        return BTreeSet::new();
    };
    code.windows(5)
        .enumerate()
        .filter(|(_, bytes)| bytes[0] == 0xe8)
        .filter_map(|(at, _)| image.call_target(start + at))
        .filter(|&target| image.function(target).is_some_and(|(begin, _)| begin == target))
        .collect()
}

/// Whether the function at `start` loads `SetOverlayIcon` from a vtable:
/// `mov r64, [r64 + 0x90]` with a 32-bit displacement.
fn loads_set_overlay_icon(image: &Image, start: usize) -> bool {
    image.function_code(start).is_some_and(|code| {
        code.windows(7).any(|bytes| {
            matches!(bytes[0], 0x48 | 0x4c)
                && bytes[1] == 0x8b
                && bytes[2] & 0xc0 == 0x80
                && bytes[2] & 0x07 != 0x04
                && u32::from_le_bytes(bytes[3..7].try_into().unwrap()) == SET_OVERLAY_ICON
        })
    })
}

fn find(image: &Image) -> Vec<Site> {
    let clsids = image.find_data(&CLSID_TASKBAR_LIST);
    let creators: Vec<usize> = image
        .lea_references(&clsids)
        .into_iter()
        .filter_map(|(_, site)| image.function(site))
        .map(|(start, _)| start)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let wrappers: BTreeSet<usize> = callers(image, &creators)
        .into_iter()
        .flat_map(|caller| calls_in(image, caller))
        .filter(|&callee| loads_set_overlay_icon(image, callee))
        .collect();
    vec![match wrappers.into_iter().collect::<Vec<_>>()[..] {
        [wrapper] => Ok(wrapper),
        ref found => Err(format!("found {} SetOverlayIcon calls beside the taskbar list, not 1", found.len())),
    }]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if image.function(sites[0]).map(|(start, _)| start) != Some(sites[0]) || !loads_set_overlay_icon(image, sites[0]) {
        return Err("the SetOverlayIcon wrapper changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the wrapper; the stub
    // keeps its arguments for the original but the icon.
    let original = unsafe { protoncord_hook::hook(image, sites[0], set_overlay_entry as *const () as usize)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// Takes the icon away (the third argument, `r8`) while a plugin asks,
/// then continues into the wrapper.
#[unsafe(naked)]
unsafe extern "C" fn set_overlay_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {on}], 0",
        "je 2f",
        "test r8, r8",
        "jz 2f",
        "push rcx",
        "push rdx",
        "push r9",
        "sub rsp, 0x20",
        "call {kept}",
        "add rsp, 0x20",
        "pop r9",
        "pop rdx",
        "pop rcx",
        "xor r8d, r8d",
        "2:",
        "jmp qword ptr [rip + {original}]",
        on = sym ON,
        kept = sym kept_badge,
        original = sym ORIGINAL,
    )
}

extern "C" fn kept_badge() {
    let _ = std::panic::catch_unwind(|| crate::log("client", "INFO", "kept the unread badge off the taskbar"));
}

fn apply(value: Option<&str>) {
    ON.store(u8::from(value.is_some()), Ordering::Relaxed);
}
