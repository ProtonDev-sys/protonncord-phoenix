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
//! leads to `STAY` (four bytes), so the call always stays. 2.0.101321
//! asks only whether the experiment is on (`test al, al; jne STAY`); there
//! the `jne` becomes a `jmp`. 2.0.101989 moves the question into a
//! function of its own, which also looks the call up and answers 1 when
//! the call should end (`call DECIDE; cmp rax, 1; jne STAY`); its `jne`
//! becomes a `jmp` the same way. The function has other callers, so it is
//! left as it is. Every write is undone when the tweak ends. Nothing is
//! checked or written while no call is idle.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::{Mutex, PoisonError};

/// The idle disconnect's analytics event, loaded only by the function that
/// ends an idle call.
const EVENT: &[u8] = b"call_idle_disconnect";
/// `test al, 1; je rel32; cmp rdx, 1; mov rax, [rbp + disp32]; je rel8`
/// (older builds where `STAY` is reached through a short jump after a shared load).
const BUCKET_TEST: Pattern = Pattern::new("A8 01 0F 84 ?? ?? ?? ?? 48 83 FA 01 48 8B 85 ?? ?? ?? ?? 74 ??");
const MISSING_REL: usize = 4;
const LOAD: usize = 12;
const LOAD_LEN: usize = 7;
const STAY_JUMP: usize = 19;
/// `test al, 1; je +0x0a; cmp rdx, 1; je rel32` (newer builds where missing
/// falls through to end the call and bucket 1 jumps straight to `STAY`).
const BUCKET_TEST_DIRECT: Pattern = Pattern::new("A8 01 74 0A 48 83 FA 01 0F 84 ?? ?? ?? ??");
const DIRECT_MISSING_JE: usize = 2;
const DIRECT_STAY_JE: usize = 8;
const DIRECT_STAY_REL: usize = 10;
const DIRECT_END: usize = 14;
/// `test al, al; jne rel32` (2.0.101321 on): whether the experiment is on,
/// asked of a function given the experiment, and `STAY` when it is.
const ENABLED_TEST: Pattern = Pattern::new("84 C0 0F 85 ?? ?? ?? ??");
const ENABLED_JNE: usize = 2;
/// `cmp rax, 1; jne rel32` (2.0.101989 on), right after a call (and its
/// `nop`) to a function that asks the experiment: 1 ends the call, and
/// anything else is `STAY`.
const DECIDED_TEST: Pattern = Pattern::new("48 83 F8 01 0F 85 ?? ?? ?? ??");
const DECIDED_JNE: usize = 4;
/// What the experiment's name holds.
const EXPERIMENT: &[u8] = b"camp-in-dm";
/// How far into the experiment's static its name (`&str`) may be: its
/// first field in 2.0.101321, its second (after a two-letter `&str`) in
/// 2.0.101652.
const NAME_WITHIN: usize = 0x30;
/// `lock dec qword ptr [rax]`: the `Arc` drop right after loading the handle at `STAY`.
const LOCK_DEC_RAX: [u8; 4] = [0xF0, 0x48, 0xFF, 0x08];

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
enum Patch {
    /// Older layout: `test al, 1; je rel32 (MISSING); cmp rdx, 1; mov rax, [rbp+x]; je rel8 (STAY)`.
    Split {
        test: usize,
        missing_rel: [u8; 4],
        stay_jump: u8,
        /// `je MISSING`'s displacement that lands on a copy of the load before `STAY`.
        stay_rel: [u8; 4],
    },
    /// Newer layout: `test al, 1; je +0x0a (END); cmp rdx, 1; je rel32 (STAY)`.
    Direct {
        test: usize,
    },
    /// A `jne rel32 (STAY)` at `jne` that becomes `nop; jmp rel32`:
    /// 2.0.101321's and 2.0.101652's `test al, al` after asking whether the
    /// experiment is on, and 2.0.101989's `cmp rax, 1` after a function
    /// that asks it.
    Stay {
        jne: usize,
    },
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
            for pattern in [BUCKET_TEST, BUCKET_TEST_DIRECT, ENABLED_TEST, DECIDED_TEST] {
                for offset in pattern.find_in(code) {
                    let test = start + offset;
                    if plan(image, test).is_some() {
                        found.push(test);
                    }
                }
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// What to write at `test`: supports both the older split-jump layout and the
/// newer direct-jump layout, validating `STAY`'s handle load in both cases.
fn plan(image: &Image, test: usize) -> Option<Patch> {
    if image.read(test, BUCKET_TEST.span()).is_some_and(|bytes| BUCKET_TEST.matches(bytes)) {
        return plan_split(image, test);
    }
    if image.read(test, BUCKET_TEST_DIRECT.span()).is_some_and(|bytes| BUCKET_TEST_DIRECT.matches(bytes)) {
        return plan_direct(image, test);
    }
    if image.read(test, ENABLED_TEST.span()).is_some_and(|bytes| ENABLED_TEST.matches(bytes)) {
        return plan_enabled(image, test);
    }
    if image.read(test, DECIDED_TEST.span()).is_some_and(|bytes| DECIDED_TEST.matches(bytes)) {
        return plan_decided(image, test);
    }
    None
}

/// Whether the static at `experiment` has a name holding the experiment's
/// among its first fields.
fn names_experiment(image: &Image, experiment: usize) -> bool {
    (0..NAME_WITHIN).step_by(8).any(|field| {
        let (Some(name), Some(length)) = (image.read_usize(experiment + field), image.read_usize(experiment + field + 8)) else {
            return false;
        };
        length <= 64
            && image.read(name, length).is_some_and(|name| name.windows(EXPERIMENT.len()).any(|part| part == EXPERIMENT))
    })
}

/// The answer tested at `test` is whether the experiment is on: just
/// before, a call is given (in `rdx`) a static with the experiment's name
/// among its first fields; and `STAY` is in the same function.
fn plan_enabled(image: &Image, test: usize) -> Option<Patch> {
    let (start, _) = image.function(test)?;
    if image.function(image.rel32(test + ENABLED_JNE + 2)?)?.0 != start {
        return None;
    }
    let body = crate::code::function(image, start)?;
    let at = body.iter().position(|ins| ins.ip() as usize == test)?;
    let before = &body[at.saturating_sub(8)..at];
    let call = before.iter().rposition(|ins| ins.mnemonic() == iced_x86::Mnemonic::Call)?;
    let experiment = before[..call].iter().rev().find_map(|ins| {
        (ins.code() == iced_x86::Code::Mov_r64_rm64
            && ins.op0_register() == iced_x86::Register::RDX
            && ins.is_ip_rel_memory_operand())
        .then(|| image.read_usize(ins.ip_rel_memory_address() as usize))?
    })?;
    names_experiment(image, experiment).then_some(Patch::Stay { jne: test + ENABLED_JNE })
}

/// 2.0.101989's: the answer tested at `test` comes from the direct call
/// just before it (a `nop` may sit between), to a function that gives a
/// call (in `rdx`) the experiment's static itself (`lea rdx, [rip+x]`);
/// and `STAY` is in the same function, where it loads the handle from
/// `[rbp + disp32]` and drops its `Arc`, as at the older builds' `STAY`.
fn plan_decided(image: &Image, test: usize) -> Option<Patch> {
    let (start, _) = image.function(test)?;
    let stay = image.rel32(test + DECIDED_JNE + 2)?;
    if image.function(stay)?.0 != start
        || image.read(stay, 3)? != [0x48, 0x8B, 0x85]
        || image.read(stay + LOAD_LEN, LOCK_DEC_RAX.len())? != LOCK_DEC_RAX
    {
        return None;
    }
    let body = crate::code::function(image, start)?;
    let at = body.iter().position(|ins| ins.ip() as usize == test)?;
    let decide = body[at.saturating_sub(2)..at]
        .iter()
        .rev()
        .take_while(|ins| ins.mnemonic() == iced_x86::Mnemonic::Call || ins.mnemonic() == iced_x86::Mnemonic::Nop)
        .find(|ins| ins.mnemonic() == iced_x86::Mnemonic::Call && ins.op0_kind() == iced_x86::OpKind::NearBranch64)?
        .near_branch64() as usize;
    let asks = crate::code::calls(&crate::code::function(image, decide)?).iter().any(|call| {
        matches!(call.args[1], crate::code::Value::Static(experiment) if names_experiment(image, experiment))
    });
    asks.then_some(Patch::Stay { jne: test + DECIDED_JNE })
}

fn plan_split(image: &Image, test: usize) -> Option<Patch> {
    let load = image.read(test + LOAD, LOAD_LEN)?;
    let jump = test + STAY_JUMP;
    let stay = (jump + 2).checked_add_signed(i8::from_le_bytes([image.read(jump + 1, 1)?[0]]) as isize)?;
    let landing = stay.checked_sub(LOAD_LEN)?;
    if image.read(landing, LOAD_LEN)? != load {
        return None;
    }
    let from = test + MISSING_REL + 4;
    let stay_rel = i32::try_from(landing as isize - from as isize).ok()?.to_le_bytes();
    Some(Patch::Split {
        test,
        missing_rel: image.read(test + MISSING_REL, 4)?.try_into().ok()?,
        stay_jump: image.read(jump, 1)?[0],
        stay_rel,
    })
}

fn plan_direct(image: &Image, test: usize) -> Option<Patch> {
    let stay = image.rel32(test + DIRECT_STAY_REL)?;
    if image.function(stay) != image.function(test) {
        return None;
    }
    // Both the fallthrough END path and `STAY` start by loading the same
    // handle from `[rbp + disp32]`, and `STAY` immediately drops its `Arc`.
    let end_load = image.read(test + DIRECT_END, LOAD_LEN)?;
    if end_load[..3] != [0x48, 0x8B, 0x85]
        || image.read(stay, LOAD_LEN)? != end_load
        || image.read(stay + LOAD_LEN, LOCK_DEC_RAX.len())? != LOCK_DEC_RAX
    {
        return None;
    }
    Some(Patch::Direct { test })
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
    let Some((func_start, _)) = image.function(test) else {
        return Err("the idle call end's bucket test is outside a function".into());
    };
    if plan(image, test).is_none() || crate::code::loads_text(image, func_start, EVENT).is_none() {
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
    let result = protoncord_hook::Image::main_module().and_then(|image| {
        // SAFETY: each write is a 1-, 2-, or 4-byte instruction update at an
        // instruction boundary; both forms are valid code, and the code runs
        // only when an idle call's timer ends.
        unsafe {
            match patch {
                Patch::Split { test, missing_rel, stay_jump, stay_rel } => {
                    let (rel, jump) = if value.is_some() { (stay_rel, 0xEB) } else { (missing_rel, stay_jump) };
                    image.patch(test + STAY_JUMP, &[jump])?;
                    image.patch(test + MISSING_REL, &rel)
                }
                Patch::Direct { test } => {
                    // When on: NOP `je +0x0a` (`74 0A` -> `90 90`) and turn
                    // `je rel32` (`0F 84`) into `nop; jmp rel32` (`90 E9`),
                    // preserving the 4-byte `STAY` displacement untouched.
                    let (missing, stay): (&[u8], &[u8]) = if value.is_some() {
                        (&[0x90, 0x90], &[0x90, 0xE9])
                    } else {
                        (&[0x74, 0x0A], &[0x0F, 0x84])
                    };
                    image.patch(test + DIRECT_STAY_JE, stay)?;
                    image.patch(test + DIRECT_MISSING_JE, missing)
                }
                Patch::Stay { jne } => {
                    // When on: `jne rel32` (`0F 85`) becomes `nop; jmp
                    // rel32` (`90 E9`), as if the experiment let the call stay.
                    let stay: &[u8] = if value.is_some() { &[0x90, 0xE9] } else { &[0x0F, 0x85] };
                    image.patch(jne, stay)
                }
            }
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

#[cfg(test)]
mod tests {
    /// Runs the locator and check, offline, on the installed Phoenix and on
    /// the Windows x64 builds kept for offline checks. Skips what is not on
    /// this PC.
    #[test]
    fn finds_the_idle_call_end_on_every_windows_build() {
        let installed = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from).or_else(|| {
            protoncord_hook::location::installed()
        });
        let builds = installed
            .filter(|path| path.is_file())
            .map(|path| ("installed".to_owned(), path))
            .into_iter()
            .chain(protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64"));
        for (target, path) in builds {
            let image = protoncord_hook::Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> =
                super::find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: {:x?}", sites.iter().map(|site| site - image.base()).collect::<Vec<_>>());
            super::check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
        }
    }
}
