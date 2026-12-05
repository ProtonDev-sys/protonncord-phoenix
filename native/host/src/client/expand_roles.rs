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

/// The role list's builder: the one function loading the pill's ID.
fn builder(image: &Image) -> Result<usize, String> {
    let ids = image.find_data(TOGGLE);
    let mut functions: Vec<usize> = image
        .lea_references(&ids)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    match functions[..] {
        [one] => Ok(one),
        _ => Err(format!("found {} role lists, not 1", functions.len())),
    }
}

/// The call in `builder` that counts the pills that fit: the first call
/// right after `movss xmm3, [rip + width]`, whose answer is then taken
/// from the number of roles (a `sub` within a few instructions).
fn fit_of(image: &Image, builder: usize) -> Result<usize, String> {
    let body = crate::code::function(image, builder).ok_or("the role list is unreadable")?;
    body.windows(2)
        .enumerate()
        .find(|(_, pair)| {
            pair[0].code() == Code::Movss_xmm_xmmm32
                && pair[0].op0_register() == Register::XMM3
                && pair[0].is_ip_rel_memory_operand()
                && pair[1].mnemonic() == Mnemonic::Call
                && pair[1].op0_kind() == OpKind::NearBranch64
        })
        .filter(|(index, _)| {
            body[index + 2..].iter().take(8).any(|next| next.mnemonic() == Mnemonic::Sub && next.op1_kind() == OpKind::Register)
        })
        .map(|(_, pair)| pair[1].near_branch64() as usize)
        .ok_or_else(|| "the role list no longer counts the roles that fit".into())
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

fn site(image: &Image) -> Result<usize, String> {
    let builder = builder(image)?;
    checked(image, fit_of(image, builder)?)
}

fn find(image: &Image) -> Vec<Site> {
    vec![site(image)]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if site(image)? != sites[0] {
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
            std::env::var_os("LOCALAPPDATA")
                .map(|local| std::path::PathBuf::from(local).join(r"DiscordPhoenix\app\Discord.exe"))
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
