//! `experiments`: User Settings shows Discord's staff-only pages,
//! Experiments, Build Overrides and Developer Options, as Vencord's
//! Experiments plugin does.
//!
//! Phoenix asks one function whether to list each settings page,
//! `is_page_visible(page, flags)`, which switches on pages 9 to 24 through
//! a jump table and returns `page != 0` for any other (see
//! `settings::locate::find_visibility`). Pages 21, 22 and 23 are those
//! three; their case is `flags & (staff | 1 << 40) != 0`, the first byte
//! being whether the account is Discord staff. While a plugin asks, the
//! tweak points the three table entries at the default path, as the host
//! does for its own page 24, and puts them back when it ends. Nothing else
//! changes: Phoenix does not think the account is staff, so nothing staff
//! only reaches Discord, and the pages show what they hold for anyone.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::{Mutex, PoisonError};

/// Experiments, Build Overrides and Developer Options.
const PAGES: [u8; 3] = [21, 22, 23];
/// The staff case the three share:
/// - 0.1.0.2498: `mov rax, 0x10000000001; jmp`
/// - 2.0.100863: `shr rdx, 40; jmp` (after a hoisted `test dl, 1` staff check)
const STAFF_CASE: Pattern = Pattern::new("48 B8 01 00 00 00 00 01 00 00 EB");
const STAFF_CASE_SHIFT: Pattern = Pattern::new("48 C1 EA 28 EB");
/// The default path, which returns `page != 0`.
const DEFAULT_PATH: Pattern = Pattern::new("85 C9 75 ?? 31 C0");

pub(crate) const TWEAK: Tweak = Tweak { title: "Staff settings pages", sites: &["page_visibility_switch"], find, check, install };

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_EXPERIMENTS,
    feature: "client.experiments",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

/// The table entries and what to write in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Plan {
    /// Each page's entry, and its own value.
    entries: [(usize, i32); 3],
    /// The entry value that sends a page to the default path.
    default: i32,
}

static PLAN: Mutex<Option<Plan>> = Mutex::new(None);

/// The three pages' entries in the switch at `site`, if each still sends
/// its page to the staff case.
fn plan(image: &Image, site: usize) -> Result<Plan, String> {
    let visibility = crate::settings::locate::visibility_at(image, site)?;
    // `visibility_at` checked the switch: its table follows the `lea`, and
    // the default path is the one its `ja` takes.
    let table = image.rel32(site + 18).ok_or("the settings page switch's table is unmapped")?;
    let default = table.checked_add_signed(visibility.value as isize).ok_or("the default path is out of range")?;
    if !image.read(default, DEFAULT_PATH.span()).is_some_and(|code| DEFAULT_PATH.matches(code)) {
        return Err("the settings page switch's default path changed".into());
    }
    let mut entries = [(0, 0); 3];
    for (slot, page) in entries.iter_mut().zip(PAGES) {
        let entry = table + usize::from(page - 9) * 4;
        let value = image.read_u32(entry).ok_or("a staff page's entry is unmapped")? as i32;
        let case = table.checked_add_signed(value as isize).ok_or("a staff page's case is out of range")?;
        let is_staff_case = image
            .read(case, STAFF_CASE.span())
            .is_some_and(|code| STAFF_CASE.matches(code))
            || image
                .read(case, STAFF_CASE_SHIFT.span())
                .is_some_and(|code| STAFF_CASE_SHIFT.matches(code));
        if !is_staff_case {
            return Err(format!("page {page} is no longer shown to staff alone"));
        }
        *slot = (entry, value);
    }
    Ok(Plan { entries, default: visibility.value })
}

fn find(image: &Image) -> Vec<Site> {
    vec![crate::settings::locate::find_visibility(image)]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    plan(image, sites[0]).map(|_| ())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    *PLAN.lock().unwrap_or_else(PoisonError::into_inner) = Some(plan(image, sites[0])?);
    Ok(())
}

fn apply(value: Option<&str>) {
    let Some(plan) = *PLAN.lock().unwrap_or_else(PoisonError::into_inner) else { return };
    let result = Image::main_module().and_then(|image| {
        for (entry, own) in plan.entries {
            let written = if value.is_some() { plan.default } else { own };
            // SAFETY: an aligned four-byte table entry in Phoenix's image,
            // written whole; either value sends the switch to a valid case.
            unsafe { image.patch(entry, &written.to_le_bytes())? };
        }
        Ok(())
    });
    match result {
        Err(error) => crate::log("client", "WARN", &format!("experiments could not change the settings pages: {error}")),
        Ok(()) if value.is_some() => {
            crate::log("client", "INFO", "settings lists Experiments, Build Overrides and Developer Options")
        }
        Ok(()) => crate::log("client", "INFO", "settings lists the staff pages to staff alone again"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads whole Phoenix builds; run with --ignored"]
    fn finds_the_staff_pages_in_every_windows_build() {
        let mut paths: Vec<std::path::PathBuf> =
            protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").map(|(_, path)| path).collect();
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            paths.push(std::path::Path::new(&local).join("DiscordPhoenix").join("app").join("Discord.exe"));
        }
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let site = crate::settings::locate::find_visibility(&image).unwrap();
            let plan = plan(&image, site).unwrap();
            eprintln!("{}: {plan:x?}", path.display());
            assert!(plan.entries.iter().all(|&(_, own)| own != plan.default));
        }
    }
}
