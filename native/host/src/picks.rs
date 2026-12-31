//! What picking an expression does: `protoncord.expressions` rules that put
//! a picked GIF or sticker in the message box instead of sending it.
//!
//! GIFs
//! Phoenix's chat pane handles a GIF pick in one function, `fn(pane, url:
//! String, ..., insert: u8, window, cx)`, with the flag as its first stack
//! argument. With the flag set, Phoenix does not send the GIF: it puts its
//! link in the message box at the cursor, after a space when the text
//! before it does not end in one, and gives the box the focus. The host
//! sets the flag while a plugin's rules ask for it, so Phoenix's own code
//! does the rest.
//!
//! The function is found by that insert: Phoenix's message box inserts the
//! link from a small closure that checks whether the text ends with a space
//! (a call given `0x20` in `r8`) and, as its next call, inserts a one-byte
//! text starting with a space (`rdx` a `lea` of it, `r8` 1) before the
//! link. Builds before 2.0.101652 load those with `push; pop r8`, later
//! ones with `mov r8d`, where the space may begin a longer text. Of the
//! functions that load that closure's vtable (the forum's new post box has
//! one too), the pick is the one that tests a byte read from its first
//! stack argument.
//!
//! Stickers
//!
//! Phoenix has no such flag for stickers. A sticker pick, from the picker
//! or from the suggestions while typing, is `fn(pane, sticker: &Sticker,
//! u8, u8, _, _, cx)`, the sticker a 0x28-byte record (its name `String`,
//! then its ID at 0x18 and format at 0x20). It first asks a small check,
//! `fn(pane, cx) -> bool`, whether the pane can send: the check reads the
//! pane's channel, an `Option<u64>` at the start of the pane (tag 1 with
//! the ID at 8), and answers `false` for none. On `false` the pick closes
//! the picker, drops the sticker and sends nothing. So while a plugin's
//! rules ask for it, the host clears that tag for the length of the pick
//! and puts it back, then types the sticker's link into the message box
//! from a thread of its own (`composer::type_text`); the user's pick is
//! the click that lets it type.
//!
//! The check is found by its code (`sub rsp, 0x28; cmp dword [rcx], 1;
//! jne; mov r8, rdx; mov rdx, [rcx + 8]; call; xor al, 1`). Since
//! 2.0.101652 the pick inlines it: it tests the tag itself (`cmp dword
//! [rcx], 1`) and makes the check's call. Of the functions whose first call
//! is the check, or the check's call after that test, the pick is the one
//! that keeps its fourth argument's byte and ends in a jump to another
//! function (the sticker's drop).

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, Register};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicU8, AtomicUsize, Ordering},
};

/// `push 0x20; pop r8; call` or, since 2.0.101652, `mov r8d, 0x20; call`:
/// a check for a trailing space.
const SPACE_CHECKS: [Pattern; 2] = [Pattern::new("6A 20 41 58 E8"), Pattern::new("41 B8 20 00 00 00 E8")];
/// Where a vtable's call methods sit, from its start.
const CALL_SLOTS: [usize; 2] = [0x18, 0x20];
/// Whether a chat pane has a channel it can send to.
const CHANNEL_CHECK: Pattern = Pattern::new("48 83 EC 28 83 39 01 75 ?? 49 89 D0 48 8B 51 08 E8 ?? ?? ?? ?? 34 01");
/// Where the check's call of its question is, from its start.
const CHANNEL_CHECK_CALL: usize = 16;
/// Where Discord serves stickers.
const STICKER_LINK: &str = "https://media.discordapp.net/stickers/";

pub(crate) const STICKER_PICK_TWEAK: Tweak =
    Tweak { title: "Sticker picks", sites: &["sticker_pick"], find: find_stickers, check: check_stickers, install: install_stickers };

/// Whether a picked sticker goes into the message box: 1 while any
/// plugin's rules say so.
static STICKER_INSERT: AtomicU8 = AtomicU8::new(0);
static STICKER_PICK: AtomicUsize = AtomicUsize::new(0);

pub(crate) const GIF_PICK_TWEAK: Tweak = Tweak { title: "GIF picks", sites: &["gif_pick"], find, check, install };

/// Whether a picked GIF goes into the message box: 1 while any plugin's
/// rules say so.
static GIF_INSERT: AtomicU8 = AtomicU8::new(0);
static GIF_PICK: AtomicUsize = AtomicUsize::new(0);

/// Sets whether picked GIFs go into the message box.
pub(crate) fn set_gif_insert(on: bool) {
    let now = u8::from(on);
    if GIF_INSERT.swap(now, Ordering::AcqRel) != now {
        let what = if on { "go into the message box, as a plugin asked" } else { "are sent again" };
        crate::log("expressions", "INFO", &format!("picked GIFs {what}"));
    }
}

/// Sets whether picked stickers go into the message box.
pub(crate) fn set_sticker_insert(on: bool) {
    let now = u8::from(on);
    if STICKER_INSERT.swap(now, Ordering::AcqRel) != now {
        let what = if on { "go into the message box, as a plugin asked" } else { "are sent again" };
        crate::log("expressions", "INFO", &format!("picked stickers {what}"));
    }
}

/// Whether this Phoenix build's sticker picks were found and hooked.
pub(crate) fn sticker_available() -> Result<(), String> {
    crate::tweaks::status(STICKER_PICK_TWEAK.title)
}

/// Whether this Phoenix build's GIF picks were found and hooked.
pub(crate) fn gif_available() -> Result<(), String> {
    crate::tweaks::status(GIF_PICK_TWEAK.title)
}

/// The start of every function that inserts a space and then text into
/// the message box.
fn insert_closures(image: &Image) -> BTreeSet<usize> {
    let starts: BTreeSet<usize> = SPACE_CHECKS
        .iter()
        .flat_map(|&pattern| image.scan(pattern))
        .filter_map(|site| image.function(site))
        .map(|(start, _)| start)
        .collect();
    starts.into_iter().filter(|&start| loads_a_space(image, start) && checks_for_a_space(image, start)).collect()
}

/// Whether the function at `start` has a `lea rdx, [rip + text]` of a
/// text starting with a space: a cheap look before decoding it.
fn loads_a_space(image: &Image, start: usize) -> bool {
    let Some(bytes) = image.function_code(start) else { return false };
    bytes.windows(7).enumerate().any(|(at, window)| {
        window[..3] == [0x48, 0x8d, 0x15] && {
            let displacement = i32::from_le_bytes([window[3], window[4], window[5], window[6]]);
            image.read((start + at + 7).wrapping_add_signed(displacement as isize), 1) == Some(b" ")
        }
    })
}

/// Whether the function at `start` checks for a trailing space and, as
/// its next call, inserts a one-byte text that is a space.
fn checks_for_a_space(image: &Image, start: usize) -> bool {
    let Some(body) = code::function(image, start) else { return false };
    let calls = code::calls(&body);
    calls.windows(2).any(|pair| {
        pair[0].args[2] == code::Value::Immediate(0x20)
            && matches!(pair[1].args, [_, code::Value::Static(text), code::Value::Immediate(1), _] if image.read(text, 1) == Some(b" "))
    })
}

/// Every function that loads a vtable calling one of `closures`.
fn closure_users(image: &Image, closures: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut tables = Vec::new();
    for &closure in closures {
        for slot in image.find_data(&(closure as u64).to_le_bytes()) {
            tables.extend(CALL_SLOTS.iter().filter_map(|offset| slot.checked_sub(*offset)));
        }
    }
    image.lea_references(&tables).into_iter().filter_map(|(_, site)| image.function(site)).map(|(start, _)| start).collect()
}

/// Where the function keeps its first stack argument, as an offset from
/// `rbp`: from its pushes, its frame and where it points `rbp`.
pub(crate) fn first_stack_argument(body: &[Instruction]) -> Option<u64> {
    let mut pushes = 0u64;
    let mut probe = None;
    let mut frame = None;
    for instruction in body.iter().take(16) {
        match instruction.code() {
            Code::Push_r64 => pushes += 1,
            Code::Mov_r32_imm32 if instruction.op0_register() == Register::EAX => probe = Some(instruction.immediate(1)),
            Code::Sub_rm64_imm32 | Code::Sub_rm64_imm8 if instruction.op0_register() == Register::RSP => {
                frame = Some(instruction.immediate(1));
            }
            Code::Sub_r64_rm64 if instruction.op0_register() == Register::RSP && instruction.op1_register() == Register::RAX => {
                frame = probe;
            }
            Code::Lea_r64_m if instruction.op0_register() == Register::RBP && instruction.memory_base() == Register::RSP => {
                // The return address, the four registers' home slots, then
                // the stack arguments.
                return (frame? + 8 * pushes + 0x28).checked_sub(instruction.memory_displacement64());
            }
            _ => {}
        }
    }
    None
}

/// Whether the function at `start` reads a byte from its first stack
/// argument and tests it.
fn tests_first_stack_byte(image: &Image, start: usize) -> bool {
    let Some(body) = code::function(image, start) else { return false };
    let Some(offset) = first_stack_argument(&body) else { return false };
    body.iter().enumerate().any(|(at, load)| {
        load.code() == Code::Mov_r8_rm8
            && load.memory_base() == Register::RBP
            && load.memory_index() == Register::None
            && load.memory_displacement64() == offset
            && body[at + 1..].iter().any(|test| {
                test.code() == Code::Test_rm8_r8 && test.op0_register() == load.op0_register() && test.op1_register() == load.op0_register()
            })
    })
}

fn find_gif_pick(image: &Image) -> Site {
    let closures = insert_closures(image);
    if closures.is_empty() {
        return Err("found no message box insert of a picked GIF".into());
    }
    let picks: Vec<usize> = closure_users(image, &closures).into_iter().filter(|&user| tests_first_stack_byte(image, user)).collect();
    match picks[..] {
        [pick] => Ok(pick),
        _ => Err(format!("found {} GIF picks, not 1", picks.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    vec![find_gif_pick(image)]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let [pick] = sites[..] else { return Err("GIF picks have 1 site".into()) };
    // The cache is of this very build: what inserts into the message box
    // is not looked for again.
    if image.function(pick).map(|(start, _)| start) != Some(pick) || !tests_first_stack_byte(image, pick) {
        return Err("the GIF pick changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the detour
    // has its signature and passes every argument on.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(gif_pick_detour, 10))? };
    GIF_PICK.store(original, Ordering::Release);
    Ok(())
}

/// The pick takes four arguments in registers and three on the stack, all
/// integers or pointers; the detour passes on more, and the extra ones are
/// slots of the caller's frame the pick does not read.
type Pick = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize, usize, usize) -> usize;

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn gif_pick_detour(
    pane: usize,
    url: usize,
    a3: usize,
    a4: usize,
    insert: usize,
    a6: usize,
    a7: usize,
    a8: usize,
    a9: usize,
    a10: usize,
) -> usize {
    // SAFETY: installed only once GIF_PICK holds the original.
    let original: Pick = unsafe { std::mem::transmute(GIF_PICK.load(Ordering::Acquire)) };
    let insert = if GIF_INSERT.load(Ordering::Relaxed) == 1 && insert & 0xff == 0 {
        crate::log("expressions", "INFO", "a picked GIF's link goes into the message box");
        (insert & !0xff) | 1
    } else {
        insert
    };
    // SAFETY: Phoenix's own call, with the insert flag perhaps set.
    unsafe { original(pane, url, a3, a4, insert, a6, a7, a8, a9, a10) }
}

/// Every chat pane's can-send check.
fn channel_checks(image: &Image) -> BTreeSet<usize> {
    image.scan(CHANNEL_CHECK).into_iter().filter(|&at| image.function(at).map(|(start, _)| start) == Some(at)).collect()
}

/// Whether the function at `start` keeps its fourth argument's byte early
/// on and ends in a jump to another function.
fn reads_as_sticker_pick(image: &Image, start: usize) -> bool {
    let (Some(body), Some((_, end))) = (code::function(image, start), image.function(start)) else { return false };
    let keeps_flag = body.iter().take(24).any(|instruction| {
        matches!(instruction.code(), Code::Mov_r8_rm8 | Code::Mov_rm8_r8)
            && instruction.op0_kind() == iced_x86::OpKind::Register
            && instruction.op1_register() == Register::R9L
    });
    let tail_call = body.iter().any(|instruction| {
        instruction.code() == Code::Jmp_rel32_64 && {
            let target = instruction.near_branch64() as usize;
            (target < start || target >= end) && image.function(target).map(|(begin, _)| begin) == Some(target)
        }
    });
    keeps_flag && tail_call
}

/// What each can-send check asks, with the channel: whether it cannot be
/// sent to.
fn check_questions(image: &Image, checks: &BTreeSet<usize>) -> BTreeSet<usize> {
    checks.iter().filter_map(|&check| image.call_target(check + CHANNEL_CHECK_CALL)).collect()
}

/// Whether the function at `start` first asks whether the pane can send:
/// through the check, or, since 2.0.101652, with the check inlined (`cmp
/// dword [rcx], 1` on the pane's channel tag, then its question).
fn asks_whether_it_can_send(image: &Image, start: usize, checks: &BTreeSet<usize>, questions: &BTreeSet<usize>) -> bool {
    let Some(body) = code::function(image, start) else { return false };
    let Some(first) = body.iter().take(32).position(|instruction| instruction.code() == Code::Call_rel32_64) else { return false };
    let target = body[first].near_branch64() as usize;
    let tests_the_tag = body[..first].iter().any(|instruction| {
        instruction.code() == Code::Cmp_rm32_imm8
            && instruction.op0_kind() == iced_x86::OpKind::Memory
            && instruction.memory_base() == Register::RCX
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 0
            && instruction.immediate(1) == 1
    });
    checks.contains(&target) || (questions.contains(&target) && tests_the_tag)
}

fn find_sticker_pick(image: &Image) -> Site {
    let checks = channel_checks(image);
    if checks.is_empty() {
        return Err("found no chat pane send check".into());
    }
    let questions = check_questions(image, &checks);
    let asked: Vec<usize> = checks.iter().chain(&questions).copied().collect();
    let callers: BTreeSet<usize> =
        image.call_references(&asked).into_iter().filter_map(|(_, site)| image.function(site)).map(|(start, _)| start).collect();
    let picks: Vec<usize> = callers
        .into_iter()
        .filter(|&caller| asks_whether_it_can_send(image, caller, &checks, &questions) && reads_as_sticker_pick(image, caller))
        .collect();
    match picks[..] {
        [pick] => Ok(pick),
        _ => Err(format!("found {} sticker picks, not 1", picks.len())),
    }
}

fn find_stickers(image: &Image) -> Vec<Site> {
    vec![find_sticker_pick(image)]
}

fn check_stickers(image: &Image, sites: &[usize]) -> Result<(), String> {
    let [pick] = sites[..] else { return Err("sticker picks have 1 site".into()) };
    let checks = channel_checks(image);
    let questions = check_questions(image, &checks);
    if image.function(pick).map(|(start, _)| start) != Some(pick)
        || !asks_whether_it_can_send(image, pick, &checks, &questions)
        || !reads_as_sticker_pick(image, pick)
    {
        return Err("the sticker pick changed".into());
    }
    Ok(())
}

unsafe fn install_stickers(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the detour
    // has its signature and passes every argument on.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(sticker_pick_detour, 10))? };
    STICKER_PICK.store(original, Ordering::Release);
    Ok(())
}

/// A sticker's link, by its ID and format: PNG and APNG stickers are
/// `.png`, Lottie ones `.json`, GIF ones `.gif`.
fn sticker_link(id: u64, format: u8) -> Option<String> {
    let extension = match format {
        1 | 2 => "png",
        3 => "json",
        4 => "gif",
        _ => return None,
    };
    (id != 0).then(|| format!("{STICKER_LINK}{id}.{extension}"))
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn sticker_pick_detour(
    pane: usize,
    sticker: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
    a7: usize,
    a8: usize,
    a9: usize,
    a10: usize,
) -> usize {
    // SAFETY: installed only once STICKER_PICK holds the original.
    let original: Pick = unsafe { std::mem::transmute(STICKER_PICK.load(Ordering::Acquire)) };
    if STICKER_INSERT.load(Ordering::Relaxed) == 0 || pane == 0 || sticker == 0 {
        // SAFETY: Phoenix's own call.
        return unsafe { original(pane, sticker, a3, a4, a5, a6, a7, a8, a9, a10) };
    }
    // SAFETY: the pane's channel and the sticker's ID and format, where
    // the check and the sticker's serializer read them.
    let (tag, channel, id, format) = unsafe {
        (
            std::ptr::read(pane as *const u32),
            std::ptr::read((pane + 8) as *const u64),
            std::ptr::read((sticker + 0x18) as *const u64),
            std::ptr::read((sticker + 0x20) as *const u8),
        )
    };
    let link = sticker_link(id, format);
    let (1, Some(link)) = (tag, link) else {
        // SAFETY: Phoenix's own call.
        return unsafe { original(pane, sticker, a3, a4, a5, a6, a7, a8, a9, a10) };
    };
    // No channel for the length of the pick: the pick closes the picker,
    // drops the sticker and sends nothing. Phoenix's thread is the only one
    // that reads the pane, and it is here.
    // SAFETY: the tag the check reads, put back before anything else runs.
    let returned = unsafe {
        std::ptr::write(pane as *mut u32, 0);
        let returned = original(pane, sticker, a3, a4, a5, a6, a7, a8, a9, a10);
        std::ptr::write(pane as *mut u32, tag);
        returned
    };
    crate::log("expressions", "INFO", "a picked sticker's link goes into the message box");
    let _ = std::thread::Builder::new().name("protoncord-sticker-pick".into()).spawn(move || {
        if let Err(why) = crate::composer::type_text(channel, &link) {
            crate::log("expressions", "WARN", &format!("a picked sticker's link was not typed: {why:?}"));
        }
    });
    returned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticker_links_follow_the_format() {
        assert_eq!(sticker_link(749054660769218631, 3).as_deref(), Some("https://media.discordapp.net/stickers/749054660769218631.json"));
        assert_eq!(sticker_link(1, 1).as_deref(), Some("https://media.discordapp.net/stickers/1.png"));
        assert_eq!(sticker_link(1, 2).as_deref(), Some("https://media.discordapp.net/stickers/1.png"));
        assert_eq!(sticker_link(1, 4).as_deref(), Some("https://media.discordapp.net/stickers/1.gif"));
        assert_eq!(sticker_link(1, 9), None);
        assert_eq!(sticker_link(0, 1), None);
    }

    /// Finds the pick in the installed Phoenix and in every kept build.
    #[test]
    #[ignore = "reads two whole Phoenix builds; run with --ignored"]
    fn finds_the_picks_in_every_build() {
        let mut paths: Vec<std::path::PathBuf> =
            protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").map(|(_, path)| path).collect();
        paths.extend(protoncord_hook::location::installed());
        for path in paths.into_iter().filter(|path| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            check(&image, &sites).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            let stickers: Vec<usize> =
                find_stickers(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            check_stickers(&image, &stickers).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            eprintln!("{}: GIF pick {:#x}, sticker pick {:#x}", path.display(), sites[0] - image.base(), stickers[0] - image.base());
        }
    }
}
