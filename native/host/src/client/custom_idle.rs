//! `custom-idle`: Discord goes idle later than its own ten minutes, or
//! never, as Equicord's CustomIdle does. The value is the minutes before
//! idle, 10 or more, or 0 for never.
//!
//! Phoenix learns whether the user is active from `GetLastInputInfo`: a
//! loop reads it about every ten seconds, and when the last input is recent
//! enough it tells Phoenix the user is active; ten minutes without that and
//! Phoenix sets the account idle. Builds up to 2208 asked through a small
//! `fn(&Duration) -> bool`; later builds inline that check into the loop,
//! so the tweak takes Phoenix's import of `GetLastInputInfo` instead, which
//! every build has. While a plugin asks, it reports input as just now while
//! the real last input is less than the value minus Phoenix's ten minutes
//! ago (always, for never), so Phoenix's own ten minutes start that much
//! later.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use windows_sys::{
    Win32::{System::SystemInformation::GetTickCount, UI::Input::KeyboardAndMouse::LASTINPUTINFO},
    core::BOOL,
};

/// Phoenix's own minutes before idle.
const PHOENIX_MINUTES: u32 = 10;
/// The most minutes the tweak takes: a day.
const MAX_MINUTES: u32 = 24 * 60;
/// What `MINUTES` holds for never.
const NEVER: u32 = 0;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Custom idle",
    sites: &["last_input_import"],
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
/// Whether the first read since the tweak went on has been logged.
static SAID: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type LastInput = unsafe extern "system" fn(*mut LASTINPUTINFO) -> BOOL;

/// Phoenix's import slot for `GetLastInputInfo`.
fn last_input_import(image: &Image) -> Option<usize> {
    image.find_import("user32.dll", "GetLastInputInfo")
}

fn find(image: &Image) -> Vec<Site> {
    vec![last_input_import(image).ok_or_else(|| "Phoenix does not import GetLastInputInfo".to_owned())]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if last_input_import(image) != Some(sites[0]) {
        return Err("the GetLastInputInfo import moved".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let original = image.read_usize(sites[0]).ok_or("unreadable import")?;
    ORIGINAL.store(original, Ordering::Release);
    // SAFETY: replaces an import slot with a function of the same signature
    // before any Phoenix code runs.
    unsafe { image.patch(sites[0], &(last_input as LastInput as usize).to_le_bytes()) }
}

/// The real last input, or just now while it is recent enough for the
/// minutes a plugin asked for.
unsafe extern "system" fn last_input(info: *mut LASTINPUTINFO) -> BOOL {
    // SAFETY: installed before the import can be reached.
    let original: LastInput = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own argument, passed on.
    let read = unsafe { original(info) };
    if read == 0 || !ON.load(Ordering::Relaxed) {
        return read;
    }
    let minutes = MINUTES.load(Ordering::Relaxed);
    // SAFETY: the call succeeded, so `info` is Phoenix's filled structure.
    let info = unsafe { &mut *info };
    // SAFETY: takes nothing.
    let now = unsafe { GetTickCount() };
    if !SAID.swap(true, Ordering::Relaxed) {
        let _ = std::panic::catch_unwind(|| {
            let when = if minutes == NEVER { "never".to_owned() } else { format!("after {minutes} minutes") };
            crate::log("client", "INFO", &format!("Phoenix read the last input; idle {when}"));
        });
    }
    if counts_as_now(minutes, now.wrapping_sub(info.dwTime)) {
        info.dwTime = now;
    }
    read
}

/// Whether input `since` milliseconds ago is reported as just now: while
/// it is less than the minutes before idle less Phoenix's own ten.
fn counts_as_now(minutes: u32, since: u32) -> bool {
    minutes == NEVER || u64::from(since) < u64::from(minutes.saturating_sub(PHOENIX_MINUTES)) * 60_000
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
    use super::{accepts, counts_as_now};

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

    #[test]
    fn input_counts_as_now_for_the_extra_minutes() {
        let minute = 60_000;
        // Never: any input, however old, is now.
        assert!(counts_as_now(0, u32::MAX));
        // Phoenix's own ten minutes: nothing changes.
        assert!(!counts_as_now(10, 0));
        // Thirty minutes: twenty extra.
        assert!(counts_as_now(30, 19 * minute));
        assert!(!counts_as_now(30, 20 * minute));
    }
}
