//! `disable-call-idle`: a DM call is not ended after a few minutes alone
//! in it, as Equicord's DisableCallIdle does.
//!
//! When the call idle timer runs out, Phoenix's `CallIdleManager` asks the
//! experiment `2026-10-camp-in-dm`: in bucket 1 it lets the user stay,
//! otherwise it ends the call ("idle call disconnect"). Right after the
//! experiment's lookup comes
//!
//! ```text
//! test al, 1;  je MISSING         ; not in the experiment: end the call
//! cmp rdx, 1;  mov rax, [rbp+x];  je STAY  ; bucket 1: stay
//! jmp END                          ; any other bucket: end the call
//! ```
//!
//! While a plugin asks, the tweak makes the `je` before `STAY` a `jmp`
//! (one byte) and points `je MISSING` at the `mov rax, [rbp+x]` that
//! leads to `STAY` (four bytes), so the call always stays. Both writes are
//! undone when the tweak ends. Nothing is checked or written while no call
//! is idle.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::{Mutex, PoisonError};

/// The idle disconnect's analytics event, loaded only by the function that
/// ends an idle call.
const EVENT: &[u8] = b"call_idle_disconnect";
/// `test al, 1; je rel32; cmp rdx, 1; mov rax, [rbp + disp32]; je rel8`.
const BUCKET_TEST: Pattern = Pattern::new("A8 01 0F 84 ?? ?? ?? ?? 48 83 FA 01 48 8B 85 ?? ?? ?? ?? 74 ??");
const MISSING_REL: usize = 4;
const LOAD: usize = 12;
const LOAD_LEN: usize = 7;
const STAY_JUMP: usize = 19;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "No idle call end",
    sites: &["camp_in_dm_test"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_DISABLE_CALL_IDLE,
    feature: "client.disable-call-idle",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

/// The installed test's address and its original bytes, once installed.
static SITE: Mutex<Option<Patch>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct Patch {
    test: usize,
    missing_rel: [u8; 4],
    stay_jump: u8,
    /// `je MISSING`'s displacement that lands on a copy of the load before
    /// `STAY`.
    stay_rel: [u8; 4],
}

/// The functions that load the analytics event's name.
fn idle_disconnects(image: &Image) -> Vec<(usize, usize)> {
    let mut found: Vec<(usize, usize)> = image
        .lea_references(&image.find_data(EVENT))
        .into_iter()
        .filter_map(|(_, site)| image.function(site))
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The bucket tests inside the idle disconnect.
fn tests(image: &Image) -> Vec<usize> {
    let mut found = Vec::new();
    for (start, _) in idle_disconnects(image) {
        if let Some(code) = image.function_code(start) {
            for offset in BUCKET_TEST.find_in(code) {
                let test = start + offset;
                if plan(image, test).is_some() {
                    found.push(test);
                }
            }
        }
    }
    found
}

/// What to write at `test`: the stay jump goes to `STAY`, and `STAY` must
/// be preceded by the same load as the one after the bucket compare.
fn plan(image: &Image, test: usize) -> Option<Patch> {
    let load = image.read(test + LOAD, LOAD_LEN)?;
    let jump = test + STAY_JUMP;
    let stay = (jump + 2).checked_add_signed(i8::from_le_bytes([image.read(jump + 1, 1)?[0]]) as isize)?;
    let landing = stay.checked_sub(LOAD_LEN)?;
    if image.read(landing, LOAD_LEN)? != load {
        return None;
    }
    let from = test + MISSING_REL + 4;
    let stay_rel = i32::try_from(landing as isize - from as isize).ok()?.to_le_bytes();
    Some(Patch {
        test,
        missing_rel: image.read(test + MISSING_REL, 4)?.try_into().ok()?,
        stay_jump: image.read(jump, 1)?[0],
        stay_rel,
    })
}

fn find(image: &Image) -> Vec<Site> {
    vec![match tests(image)[..] {
        [test] => Ok(test),
        ref found => Err(format!("found {} camp-in-DM bucket tests in the idle call end, not 1", found.len())),
    }]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[test] = sites else {
        return Err("the idle call end needs one site".into());
    };
    let Some(bytes) = image.read(test, BUCKET_TEST.span()) else {
        return Err("the idle call end's bucket test is unreadable".into());
    };
    let Some((func_start, _)) = image.function(test) else {
        return Err("the idle call end's bucket test is outside a function".into());
    };
    if !BUCKET_TEST.matches(bytes)
        || plan(image, test).is_none()
        || crate::code::loads_text(image, func_start, EVENT).is_none()
    {
        return Err("the idle call end's bucket test changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let patch = plan(image, sites[0]).ok_or("the idle call end's bucket test changed")?;
    *SITE.lock().unwrap_or_else(PoisonError::into_inner) = Some(patch);
    Ok(())
}

fn apply(value: Option<&str>) {
    let Some(patch) = *SITE.lock().unwrap_or_else(PoisonError::into_inner) else {
        return;
    };
    let (rel, jump) = if value.is_some() { (patch.stay_rel, 0xEB) } else { (patch.missing_rel, patch.stay_jump) };
    let result = protoncord_hook::Image::main_module().and_then(|image| {
        // SAFETY: a jump's one-byte opcode and a displacement within one
        // cache line, each written whole; both forms are valid code. The
        // code runs only when an idle call's timer ends.
        unsafe {
            image.patch(patch.test + STAY_JUMP, &[jump])?;
            image.patch(patch.test + MISSING_REL, &rel)
        }
    });
    match result {
        Err(error) => {
            crate::log("client", "WARN", &format!("disable-call-idle could not change the idle call end: {error}"));
        }
        Ok(()) if value.is_some() => crate::log("client", "INFO", "an idle DM call now stays, as in the camp-in-DM experiment"),
        Ok(()) => crate::log("client", "INFO", "an idle DM call ends again"),
    }
}
