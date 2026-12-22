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
//!
//! Since 2.0.101321 the badges have no IDs: the Friends row hands its count
//! to the Friends item it makes, `fn(out, count: u32, ..)`, which the tweak
//! hooks the same way. No count of message requests is drawn there for it
//! to find, so in those builds only the friends count can be hidden.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use iced_x86::{Code, Mnemonic, OpKind, Register};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

const FRIENDS_ID: &[u8] = b"dm-friends-badge";
/// The Friends row's ID, and the key of the Friends item's name.
const FRIENDS_ROW: &[u8] = b"dm-friends-row";
const FRIENDS_KEY: &[u8] = b"FRIENDS";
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
/// Whether the hooked function is 2.0.101321's Friends item.
static ITEM: AtomicBool = AtomicBool::new(false);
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

/// 2.0.101321's Friends item: what the Friends row calls with a count in
/// `edx`, copied from another register in the call's argument setup, and
/// that loads the item's name. Until 2.0.101989 the `mov edx, r32` is just
/// before the call; 2.0.102028 sets `r8d` in between.
fn friends_item(image: &Image) -> Result<usize, String> {
    let rows: Vec<usize> = image
        .lea_references(&image.find_data(FRIENDS_ROW))
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    let mut found: Vec<usize> = rows
        .into_iter()
        .filter_map(|row| crate::code::function(image, row))
        .flat_map(|body| {
            let count_in_edx = |index: usize| {
                crate::code::last_write(&body, index, Register::RDX).is_some_and(|at| {
                    let count = &body[at];
                    matches!(count.code(), Code::Mov_r32_rm32 | Code::Mov_rm32_r32)
                        && count.op0_kind() == OpKind::Register
                        && count.op0_register() == Register::EDX
                        && count.op1_kind() == OpKind::Register
                })
            };
            body.iter()
                .enumerate()
                .filter(|&(index, call)| {
                    call.mnemonic() == Mnemonic::Call && call.op0_kind() == OpKind::NearBranch64 && count_in_edx(index)
                })
                .map(|(_, call)| call.near_branch64() as usize)
                .collect::<Vec<_>>()
        })
        .filter(|&target| crate::code::loads_text(image, target, FRIENDS_KEY).is_some())
        .collect();
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [item] => Ok(item),
        _ => Err(format!("found {} Friends items given a count, not 1", found.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    let friends = badges(image, FRIENDS_ID).map(|(_, function)| function);
    let requests = badges(image, REQUESTS_ID).map(|(_, function)| function);
    if friends.is_err() && requests.is_err() && image.find_data(FRIENDS_ID).is_empty() {
        let item = friends_item(image);
        return vec![item.clone(), item];
    }
    vec![friends, requests]
}

/// What the functions at the sites take.
enum Drawn {
    /// 2.0.101321's Friends item: only the count.
    Item,
    /// A badge's ID and its count: the friends' ID, and the requests'.
    Badges(usize, usize),
}

fn drawn(image: &Image, sites: &[usize]) -> Result<Drawn, String> {
    if friends_item(image).ok() == Some(sites[0]) {
        return Ok(Drawn::Item);
    }
    let (friends, requests) = (badges(image, FRIENDS_ID)?, badges(image, REQUESTS_ID)?);
    if [friends.1, requests.1] != sites[..] {
        return Err("the DM list's badges changed".into());
    }
    // Each ID is found once in the builds seen; the first is the one used.
    Ok(Drawn::Badges(friends.0[0], requests.0[0]))
}

/// What installing will ask of the image is asked here, so that a start
/// prepared ahead has every answer.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    drawn(image, sites).map(drop)
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let Drawn::Badges(friends, requests) = drawn(image, sites)? else {
        ITEM.store(true, Ordering::Release);
        // SAFETY: as below; the stub keeps every argument but the count.
        let original = unsafe { protoncord_hook::hook(image, sites[0], item_stub as *const () as usize)? };
        FIRST_ORIGINAL.store(original, Ordering::Release);
        return Ok(());
    };
    FRIENDS_AT.store(friends, Ordering::Release);
    REQUESTS_AT.store(requests, Ordering::Release);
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

/// As [`first_stub`], for 2.0.101321's Friends item, which takes the
/// count in `edx`.
#[unsafe(naked)]
unsafe extern "C" fn item_stub() {
    std::arch::naked_asm!(
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x28",
        "mov ecx, edx",
        "call {count}",
        "add rsp, 0x28",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "mov edx, eax",
        "jmp qword ptr [rip + {original}]",
        count = sym friends_count,
        original = sym FIRST_ORIGINAL,
    )
}

/// The count to draw for the badge `id`: 0 when a plugin hides it.
unsafe extern "C" fn count(id: usize, count: u32) -> u32 {
    let kind = if id == FRIENDS_AT.load(Ordering::Relaxed) {
        FRIENDS
    } else if id == REQUESTS_AT.load(Ordering::Relaxed) {
        REQUESTS
    } else {
        0
    };
    shown(kind, count)
}

/// The count of pending friend requests to draw on 2.0.101321's Friends
/// item.
unsafe extern "C" fn friends_count(count: u32) -> u32 {
    shown(FRIENDS, count)
}

/// The count of `kind` to draw: 0 when a plugin hides it.
fn shown(kind: u8, count: u32) -> u32 {
    let hide = HIDE.load(Ordering::Acquire);
    if hide == 0 || count == 0 {
        return count;
    }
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
    let hide = value.and_then(hidden).unwrap_or(0);
    HIDE.store(hide, Ordering::Release);
    if hide & REQUESTS != 0 && ITEM.load(Ordering::Acquire) {
        crate::log("client", "INFO", "this Discord draws no count of message requests in the DM list to hide");
    }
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
        for path in crate::windows_builds() {
            let target = path.display().to_string();
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: friends {:x}, requests {:x}", sites[0] - image.base(), sites[1] - image.base());
        }
    }
}
