//! `expand-roles`: a profile lists all of a member's roles, as Vencord's
//! AlwaysExpandRoles does.
//!
//! A profile's role list is built by the one function loading the element
//! ID `pb-roles-toggle-ix`. It asks a small function how many of the
//! roles' pills fit in two rows, `fn(widths: *const f32, count, ..) ->
//! (usize, f32)`, called right after `movss xmm3, [rip + width]`, and shows
//! that many with a **View All Roles** pill, or all of them once that pill
//! was clicked. The fit has that one caller, and works through an inner
//! function, `fn(widths, count, reserved: f32) -> usize`, which it calls
//! twice and nothing else calls; both are checked. While a plugin asks, the
//! fit answers every role, so the list shows them all and draws no pill.
//! (The inner function itself starts with an instruction the hook cannot
//! move.)

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use iced_x86::{Code, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The element ID of the role list's View All Roles pill.
const TOGGLE: &[u8] = b"pb-roles-toggle-ix";
/// Newer builds name the toggle element `profile.roles-toggle` inside a child
/// builder whose caller chain computes the fit.
const TOGGLE_V2: &[u8] = b"profile.roles-toggle";

pub(crate) const TWEAK: Tweak = Tweak { title: "Expand roles", sites: &["profile_role_fit"], find, check, install };

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_EXPAND_ROLES,
    feature: "client.expand-roles",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

static ON: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// Lists expanded since the tweak was turned on, for the log.
static EXPANDED: AtomicUsize = AtomicUsize::new(0);

fn functions_loading(image: &Image, needle: &[u8]) -> Vec<usize> {
    let ids = image.find_data(needle);
    let mut functions: Vec<usize> = image
        .lea_references(&ids)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    functions
}

/// The role list's toggle builder: the one function loading the pill's ID.
fn builder(image: &Image) -> Result<usize, String> {
    let mut functions = functions_loading(image, TOGGLE);
    if functions.is_empty() {
        functions = functions_loading(image, TOGGLE_V2);
    }
    match functions[..] {
        [one] => Ok(one),
        _ => Err(format!("found {} role lists, not 1", functions.len())),
    }
}

/// Calls in `func` that count the pills that fit: a direct call within four
/// instructions of `movss xmm3, [rip + width]`, whose answer is then taken
/// from the number of roles (a `sub` within a few instructions).
fn fits_in(image: &Image, func: usize) -> Vec<usize> {
    let Some(body) = crate::code::function(image, func) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (index, ins) in body.iter().enumerate() {
        if ins.code() != Code::Movss_xmm_xmmm32
            || ins.op0_register() != Register::XMM3
            || !ins.is_ip_rel_memory_operand()
        {
            continue;
        }
        let Some(call_offset) = body[index + 1..]
            .iter()
            .take(4)
            .position(|next| next.mnemonic() == Mnemonic::Call)
        else {
            continue;
        };
        let call_idx = index + 1 + call_offset;
        let call = &body[call_idx];
        if call.op0_kind() != OpKind::NearBranch64 {
            continue;
        }
        let after = &body[call_idx + 1..];
        if after.iter().take(16).any(|next| next.mnemonic() == Mnemonic::Sub && next.op1_kind() == OpKind::Register)
            || passes_on_to_subtract(image, after)
        {
            found.push(call.near_branch64() as usize);
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// Whether the answer in `rax` is handed to the next call as an argument
/// that call takes from the number of roles (`sub reg, r9` early in it), as
/// 2.0.101321 does rather than subtracting itself.
fn passes_on_to_subtract(image: &Image, after: &[iced_x86::Instruction]) -> bool {
    let Some(call) = after.iter().take(16).position(|next| next.mnemonic() == Mnemonic::Call) else {
        return false;
    };
    let Some(argument) = after[..call].iter().rev().find_map(|ins| {
        (ins.code() == Code::Mov_r64_rm64 || ins.code() == Code::Mov_rm64_r64)
            .then(|| (ins.op0_register(), ins.op1_register()))
            .filter(|&(to, from)| from == Register::RAX && matches!(to, Register::RCX | Register::RDX | Register::R8 | Register::R9))
            .map(|(to, _)| to)
    }) else {
        return false;
    };
    let target = after[call];
    target.op0_kind() == OpKind::NearBranch64
        && crate::code::function(image, target.near_branch64() as usize).is_some_and(|callee| {
            callee.iter().take(24).any(|ins| {
                ins.mnemonic() == Mnemonic::Sub && ins.op1_kind() == OpKind::Register && ins.op1_register() == argument
            })
        })
}

/// Checks the fit's shape: its inner count, the first function it calls,
/// is called twice by it and by nothing else, and the fit has one caller.
fn checked(image: &Image, fit: usize) -> Result<usize, String> {
    let calls = crate::code::calls(&crate::code::function(image, fit).ok_or("the role fit is unreadable")?);
    let inner = calls.first().map(|call| call.target).ok_or("the role fit calls nothing")?;
    let from_fit = calls.iter().filter(|call| call.target == inner).count();
    let everywhere = image.call_references(&[inner]).len();
    if from_fit != 2 || everywhere != 2 {
        return Err(format!("the role fit's count is called {everywhere} times, {from_fit} from the fit, not 2"));
    }
    let fit_callers = image.call_references(&[fit]).len();
    if fit_callers != 1 {
        return Err(format!("the role fit has {fit_callers} callers, not 1"));
    }
    Ok(fit)
}

fn callers_of(image: &Image, targets: &[usize]) -> Vec<usize> {
    let mut callers: Vec<usize> = image
        .call_references(targets)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    callers
}

fn site(image: &Image) -> Result<usize, String> {
    let toggle = builder(image)?;
    // Older builds compute the fit directly inside `toggle`; newer builds
    // split the toggle pill into a child renderer called up to two levels
    // down (three since 2.0.101321) from the profile popout that runs the
    // fit. The nearest level with a fit decides.
    let mut frontier = vec![toggle];
    for _ in 0..=3 {
        let mut fits: Vec<usize> = frontier
            .iter()
            .flat_map(|&func| fits_in(image, func))
            .filter(|&fit| checked(image, fit).is_ok())
            .collect();
        fits.sort_unstable();
        fits.dedup();
        if !fits.is_empty() {
            return match fits[..] {
                [one] => Ok(one),
                _ => Err(format!("found {} role fit candidates, not 1", fits.len())),
            };
        }
        frontier = callers_of(image, &frontier);
        if frontier.is_empty() {
            break;
        }
    }
    Err("the role list no longer counts the roles that fit".into())
}

fn find(image: &Image) -> Vec<Site> {
    vec![site(image)]
}

/// The code at the cached site: a fit that counts twice, through one
/// function. The cache is of this very build, so a search again would
/// only find the same fit.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let calls = crate::code::calls(&crate::code::function(image, sites[0]).ok_or("the role fit is unreadable")?);
    let inner = calls.first().map(|call| call.target).ok_or("the role fit calls nothing")?;
    if calls.iter().filter(|call| call.target == inner).count() != 2 {
        return Err("the role list's count moved".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the stub
    // keeps its arguments for the original.
    let original = unsafe { protoncord_hook::hook(image, sites[0], fit_entry as *const () as usize)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// Called by the stub with the number of roles and how many Phoenix fit:
/// the number to show.
extern "C" fn shown(count: usize, fitted: usize) -> usize {
    if fitted < count {
        let expanded = EXPANDED.fetch_add(1, Ordering::Relaxed) + 1;
        if expanded <= 3 || expanded.is_multiple_of(100) {
            let _ = std::panic::catch_unwind(|| {
                crate::log("client", "INFO", &format!("a role list shows all {count} roles, not {fitted} ({expanded} so far)"));
            });
        }
    }
    count
}

/// While a plugin asks, runs the fit (for the width it leaves in `xmm0`)
/// and answers every role; otherwise goes on to it untouched. The fit
/// takes two arguments on the stack; four are copied for it.
#[unsafe(naked)]
unsafe extern "C" fn fit_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {on}], 0",
        "jne 2f",
        "jmp qword ptr [rip + {original}]",
        "2:",
        "sub rsp, 0x58",
        "mov qword ptr [rsp + 0x50], rdx",
        "mov rax, qword ptr [rsp + 0x80]",
        "mov qword ptr [rsp + 0x20], rax",
        "mov rax, qword ptr [rsp + 0x88]",
        "mov qword ptr [rsp + 0x28], rax",
        "mov rax, qword ptr [rsp + 0x90]",
        "mov qword ptr [rsp + 0x30], rax",
        "mov rax, qword ptr [rsp + 0x98]",
        "mov qword ptr [rsp + 0x38], rax",
        "call qword ptr [rip + {original}]",
        "movss dword ptr [rsp + 0x40], xmm0",
        "mov rcx, qword ptr [rsp + 0x50]",
        "mov rdx, rax",
        "call {shown}",
        "movss xmm0, dword ptr [rsp + 0x40]",
        "add rsp, 0x58",
        "ret",
        on = sym ON,
        original = sym ORIGINAL,
        shown = sym shown,
    )
}

fn apply(value: Option<&str>) {
    EXPANDED.store(0, Ordering::Relaxed);
    ON.store(value.is_some(), Ordering::Release);
    crate::window::refresh();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_role_fit_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            protoncord_hook::location::installed()
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let found = site(&image).unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &[found]).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: role fit {:x}", found - image.base());
        }
    }
}
