//! `no-pending-count`: no count of pending friend requests or message
//! requests in the DM list, as Vencord's NoPendingCount does. The value
//! names the counts to hide: `friends`, `requests`, or both, separated by
//! a comma.
//!
//! The DM list draws the badges on its Friends and Message Requests rows
//! through a function that animates a count badge,
//! `fn(out, id: &str, count: u32, ..)`, called with the element IDs
//! `dm-friends-badge` and `dm-message-requests-badge`. Some builds share one
//! such function between the two rows, others have one for each. The tweak
//! finds each from the call after the `lea` of its ID and hooks it: a count
//! it hides is handed on as 0, which Phoenix draws as no badge. Turned off,
//! the badges come back with the DM list's next frame.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const FRIENDS_ID: &[u8] = b"dm-friends-badge";
const REQUESTS_ID: &[u8] = b"dm-message-requests-badge";
/// `lea rdx, [rip + disp32]`: the ID as the function's second argument.
const LOADS_ID: [u8; 3] = [0x48, 0x8d, 0x15];
/// How far after loading the ID the call may be.
const CALL_WITHIN: usize = 0x30;
/// `mov dword ptr [rbp + disp32], r9d`: the function keeps the count.
const KEEPS_COUNT: Pattern = Pattern::new("44 89 8D ?? ?? ?? ??");
/// How early in the function it does.
const KEEPS_COUNT_WITHIN: usize = 0x80;

/// The counts a plugin hides.
const FRIENDS: u8 = 1;
const REQUESTS: u8 = 2;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "No pending count",
    sites: &["pending_friends_badge", "pending_requests_badge"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_NO_PENDING_COUNT,
    feature: "client.no-pending-count",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts,
    apply,
};

/// The counts hidden, and those whose hiding was logged since.
static HIDE: AtomicU8 = AtomicU8::new(0);
static LOGGED: AtomicU8 = AtomicU8::new(0);
/// Where each ID is, as Phoenix passes it.
static FRIENDS_AT: AtomicUsize = AtomicUsize::new(0);
static REQUESTS_AT: AtomicUsize = AtomicUsize::new(0);
static FIRST_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SECOND_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The IDs found in the image, each with the function its row calls with
/// it.
fn badges(image: &Image, id: &[u8]) -> Result<(Vec<usize>, usize), String> {
    let name = String::from_utf8_lossy(id);
    let ids = image.find_data(id);
    let mut functions: Vec<usize> = image
        .lea_references(&ids)
        .into_iter()
        .filter(|&(_, site)| image.read(site, LOADS_ID.len()) == Some(&LOADS_ID[..]))
        .filter_map(|(_, site)| {
            (site + 7..site + 7 + CALL_WITHIN).find_map(|at| {
                image.call_target(at).filter(|&target| image.function(target).is_some_and(|(start, _)| start == target))
            })
        })
        .filter(|&function| keeps_count(image, function))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    match functions[..] {
        [function] => Ok((ids, function)),
        _ => Err(format!("found {} functions that draw {name}, not 1", functions.len())),
    }
}

/// Whether the function at `start` keeps its fourth argument, the count,
/// early on.
fn keeps_count(image: &Image, start: usize) -> bool {
    image.function_code(start).is_some_and(|code| !KEEPS_COUNT.find_in(&code[..code.len().min(KEEPS_COUNT_WITHIN)]).is_empty())
}

fn find(image: &Image) -> Vec<Site> {
    vec![badges(image, FRIENDS_ID).map(|(_, function)| function), badges(image, REQUESTS_ID).map(|(_, function)| function)]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let found: Vec<usize> = find(image).into_iter().collect::<Result<_, _>>()?;
    if found != sites {
        return Err("the DM list's badges changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let (friends, _) = badges(image, FRIENDS_ID)?;
    let (requests, _) = badges(image, REQUESTS_ID)?;
    // Each ID is found once in the builds seen; the first is the one used.
    FRIENDS_AT.store(friends[0], Ordering::Release);
    REQUESTS_AT.store(requests[0], Ordering::Release);
    // SAFETY: the caller guarantees no thread runs the functions; each stub
    // keeps every register and stack argument for the original but the
    // count.
    unsafe {
        FIRST_ORIGINAL.store(protoncord_hook::hook(image, sites[0], first_stub as *const () as usize)?, Ordering::Release);
        if sites[1] != sites[0] {
            SECOND_ORIGINAL.store(protoncord_hook::hook(image, sites[1], second_stub as *const () as usize)?, Ordering::Release);
        }
    }
    Ok(())
}

/// Hands the ID and count to [`count`], then runs the badge function with
/// the count it returns in place of the one given.
#[unsafe(naked)]
unsafe extern "C" fn first_stub() {
    std::arch::naked_asm!(
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x28",
        "mov rcx, rdx",
        "mov edx, r9d",
        "call {count}",
        "add rsp, 0x28",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "mov r9d, eax",
        "jmp qword ptr [rip + {original}]",
        count = sym count,
        original = sym FIRST_ORIGINAL,
    )
}

/// As [`first_stub`], for a build with a second badge function.
#[unsafe(naked)]
unsafe extern "C" fn second_stub() {
    std::arch::naked_asm!(
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x28",
        "mov rcx, rdx",
        "mov edx, r9d",
        "call {count}",
        "add rsp, 0x28",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "mov r9d, eax",
        "jmp qword ptr [rip + {original}]",
        count = sym count,
        original = sym SECOND_ORIGINAL,
    )
}

/// The count to draw for the badge `id`: 0 when a plugin hides it.
unsafe extern "C" fn count(id: usize, count: u32) -> u32 {
    let hide = HIDE.load(Ordering::Acquire);
    if hide == 0 || count == 0 {
        return count;
    }
    let kind = if id == FRIENDS_AT.load(Ordering::Relaxed) {
        FRIENDS
    } else if id == REQUESTS_AT.load(Ordering::Relaxed) {
        REQUESTS
    } else {
        0
    };
    if hide & kind == 0 {
        return count;
    }
    if LOGGED.fetch_or(kind, Ordering::AcqRel) & kind == 0 {
        let what = if kind == FRIENDS { "pending friend requests" } else { "message requests" };
        let _ = std::panic::catch_unwind(|| {
            crate::log("client", "INFO", &format!("the DM list hides its count of {count} {what}"));
        });
    }
    0
}

fn accepts(value: &str) -> bool {
    hidden(value).is_some()
}

/// The counts `value` names: `friends`, `requests`, or both.
fn hidden(value: &str) -> Option<u8> {
    value.split(',').map(str::trim).try_fold(0, |hide, name| match name {
        "friends" => Some(hide | FRIENDS),
        "requests" => Some(hide | REQUESTS),
        _ => None,
    })
}

fn apply(value: Option<&str>) {
    LOGGED.store(0, Ordering::Release);
    HIDE.store(value.and_then(hidden).unwrap_or(0), Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_counts_to_hide() {
        assert_eq!(hidden("friends"), Some(FRIENDS));
        assert_eq!(hidden("requests"), Some(REQUESTS));
        assert_eq!(hidden("friends,requests"), Some(FRIENDS | REQUESTS));
        assert_eq!(hidden("requests, friends"), Some(FRIENDS | REQUESTS));
        for bad in ["", "all", "friends,", "Friends", "friends;requests"] {
            assert!(!accepts(bad), "{bad}");
        }
    }

    #[test]
    fn finds_the_dm_list_badges_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            std::env::var_os("LOCALAPPDATA")
                .map(|local| std::path::PathBuf::from(local).join(r"DiscordPhoenix\app\Discord.exe"))
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: friends {:x}, requests {:x}", sites[0] - image.base(), sites[1] - image.base());
        }
    }
}
