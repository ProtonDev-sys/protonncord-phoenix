//! `custom-idle`: Discord goes idle later than its own ten minutes, or
//! never, as Equicord's CustomIdle does. The value is the minutes before
//! idle, 10 or more, or 0 for never.
//!
//! Phoenix's only use of `GetLastInputInfo` is a small function,
//! `fn(&Duration) -> bool`, that says whether there was input within the
//! duration. A loop asks it every ten seconds with ten seconds, and each
//! yes tells Phoenix the user is active; ten minutes without one and
//! Phoenix sets the account idle. While a plugin asks, the tweak also says
//! yes while the last input is less than the value minus Phoenix's ten
//! minutes ago (always, for never), so Phoenix's own ten minutes start that
//! much later. It asks the function itself, with that longer duration.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::{
    sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    time::Duration,
};

/// `call qword ptr [rip + slot]`.
const INDIRECT_CALL: Pattern = Pattern::new("FF 15 ?? ?? ?? ??");
/// Phoenix's own minutes before idle.
const PHOENIX_MINUTES: u32 = 10;
/// The most minutes the tweak takes: a day.
const MAX_MINUTES: u32 = 24 * 60;
/// What `MINUTES` holds for never.
const NEVER: u32 = 0;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Custom idle",
    sites: &["recent_input"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_CUSTOM_IDLE,
    feature: "client.custom-idle",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts,
    apply,
};

static ON: AtomicBool = AtomicBool::new(false);
static MINUTES: AtomicU32 = AtomicU32::new(NEVER);
/// Whether the first question since the tweak went on has been logged.
static SAID: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type RecentInput = unsafe extern "C" fn(*const Duration) -> bool;

/// The functions that call `GetLastInputInfo` through Phoenix's import.
fn callers_of_last_input(image: &Image) -> Vec<usize> {
    let Some(slot) = image.find_import("user32.dll", "GetLastInputInfo") else {
        return Vec::new();
    };
    let mut found: Vec<usize> = image
        .scan(INDIRECT_CALL)
        .into_iter()
        .filter(|&call| image.rel32(call + 2) == Some(slot))
        .filter_map(|call| image.function(call))
        .map(|(start, _)| start)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

fn find(image: &Image) -> Vec<Site> {
    vec![match callers_of_last_input(image)[..] {
        [function] => Ok(function),
        ref found => Err(format!("found {} functions that read the last input, not 1", found.len())),
    }]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if callers_of_last_input(image) != sites {
        return Err("the function that reads the last input changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the detour
    // takes and returns what it does.
    let original = unsafe { protoncord_hook::hook(image, sites[0], recent_input as *const () as usize)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// Phoenix's answer, or yes while the last input is recent enough for the
/// minutes a plugin asked for.
unsafe extern "C" fn recent_input(within: *const Duration) -> bool {
    // SAFETY: installed before the hook can be reached.
    let original: RecentInput = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own argument, passed on.
    let recent = unsafe { original(within) };
    if !ON.load(Ordering::Relaxed) {
        return recent;
    }
    let minutes = MINUTES.load(Ordering::Relaxed);
    if !SAID.swap(true, Ordering::Relaxed) {
        let _ = std::panic::catch_unwind(|| {
            // SAFETY: Phoenix's own argument.
            let asked = unsafe { (*within).as_secs() };
            let when = if minutes == NEVER { "never".to_owned() } else { format!("after {minutes} minutes") };
            crate::log("client", "INFO", &format!("Phoenix asked for input in the last {asked} s; idle {when}"));
        });
    }
    if recent {
        return true;
    }
    let longer = Duration::from_secs(u64::from(minutes.saturating_sub(PHOENIX_MINUTES)) * 60);
    // SAFETY: a duration on this stack, for the same function.
    minutes == NEVER || unsafe { original(&longer) }
}

fn accepts(value: &str) -> bool {
    value.parse::<u32>().is_ok_and(|minutes| minutes == NEVER || (PHOENIX_MINUTES..=MAX_MINUTES).contains(&minutes))
}

fn apply(value: Option<&str>) {
    if let Some(minutes) = value.and_then(|value| value.parse::<u32>().ok()) {
        MINUTES.store(minutes, Ordering::Relaxed);
    }
    SAID.store(false, Ordering::Relaxed);
    ON.store(value.is_some(), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::accepts;

    #[test]
    fn takes_never_or_ten_minutes_to_a_day() {
        assert!(accepts("0"));
        assert!(accepts("10"));
        assert!(accepts("1440"));
        assert!(!accepts("5"));
        assert!(!accepts("1441"));
        assert!(!accepts("ten"));
        assert!(!accepts(""));
    }
}
