//! The message hover bar: the row of buttons Phoenix draws over a hovered
//! message (`discord-desktop/src/chat/hover_bar.rs`).
//!
//! Its render is `fn(props: &HoverBarProps, cx, u8) -> element`. The props
//! are the same in 0.1.0.2208 and 0.1.0.2498:
//!
//! | Offset | What |
//! |---|---|
//! | `+0x00` | quick reactions, a `Vec` of 0xF0-byte emojis (capacity, pointer, length) |
//! | `+0x18` | the extra buttons, a `Vec<u8>` of kinds (below), empty without Shift |
//! | `+0x30` | Shift is held |
//! | `+0x31` | whether the quick reactions are drawn (not with Shift) |
//! | `+0x38` | the message's ID, which every button's element ID and click carry |
//! | `+0x4C` | a message that can only be deleted: the bar is one Delete button |
//! | `+0x6A` | the button whose pop-up is open, `0xFF` for none |
//!
//! The extra buttons' kinds: 0 Copy Message ID, 1 Copy Link, 2 Configure,
//! 3 Mark Unread, 4 Bookmark (Remove Bookmark), 5 Pin (Unpin), 6 Create
//! Thread, 7 Reply to your own message.
//!
//! The row's content builder, which calls the render, first brings the
//! props up to date with the row's hover state, a packed word: bit 0 Shift,
//! bit 8 Copy Message ID shown, bit 16 into `+0x66`, bit 24 hides Bookmark,
//! bits 32–39 into `+0x69`. From it the extra buttons are made by
//! `fn(out, &permissions, shift: bool, copy_id: bool, bookmark: bool)`,
//! which writes the kinds and their conditions as pairs, then keeps those
//! that hold, and sets `+0x30`/`+0x31` from `shift`. 2208 calls it through a
//! small update function; 2498 inlines that into the content builder. To
//! show Shift's buttons without Shift, the tweak passes `shift` as true.
//! The render reads only `+0x31` of the two.
//!
//! Anchors:
//! - the render: the only function loading the element ID `hover-bar`
//!   (followed by its label `Message Actions`) is the bar's frame; of its
//!   callers, the render is the one that loads the template `msg-bar-{}` and
//!   reads the message, the open pop-up and the Delete-only flag from its
//!   props (2498 moves the Delete-only bar into a function of its own, which
//!   also builds the frame);
//! - the buttons: of the functions the render's callers call, directly or
//!   one call deeper, the one that tests `shift` (`r8b`) first and stores
//!   the kinds 2 to 7 as bytes two apart. 2.0.101652 calls the render
//!   from the row through two small wrappers, which are looked through.

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use std::{
    collections::BTreeSet,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// The frame's element ID, then its label.
const FRAME_ID: &[u8] = b"hover-barMessage Actions";
/// `msg-bar-{}` in Rust's compact template form.
const BUTTON_TEMPLATE: &[u8] = b"\x08msg-bar-\xc0";

/// Where the props keep the message, the open pop-up and the Delete-only
/// flag, which the render reads first. 2.0.101989's props have 0x20 bytes
/// more before the message.
const PROPS: [[usize; 3]; 2] = [[0x38, 0x6a, 0x4c], [0x58, 0x8a, 0x6c]];

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Message hover bar",
    sites: &["hover_bar_render", "hover_bar_buttons"],
    find,
    check,
    install,
};

pub(crate) const SHOW_ALL_CLIENT: crate::client::ClientTweak = crate::client::ClientTweak {
    name: protoncord_phoenix_api::TWEAK_SHOW_ALL_MESSAGE_BUTTONS,
    feature: "client.show-all-message-buttons",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: crate::client::no_value,
    apply: show_all,
};

fn show_all(value: Option<&str>) {
    SHOWN.store(false, Ordering::Release);
    SHOW_ALL.store(value.is_some(), Ordering::Release);
}

/// `(out, &permissions, shift, copy_id, bookmark) -> out`.
type Buttons = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize;

static BUTTONS: OnceLock<Buttons> = OnceLock::new();
/// Whether Shift's buttons are shown without Shift.
static SHOW_ALL: AtomicBool = AtomicBool::new(false);
/// Whether that has been logged since it was last turned on.
static SHOWN: AtomicBool = AtomicBool::new(false);

fn frames(image: &Image) -> Vec<usize> {
    let anchors = image.find_data(FRAME_ID);
    let mut found: Vec<usize> = image
        .lea_references(&anchors)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The callers of `target`, as function starts.
fn callers(image: &Image, target: usize) -> BTreeSet<usize> {
    image
        .call_references(&[target])
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect()
}

fn loads_template(image: &Image, function: usize) -> bool {
    code::loads_text(image, function, BUTTON_TEMPLATE).is_some()
}

/// Whether the render at `start` reads the props as this module expects:
/// the message, the open pop-up and the Delete-only flag from `rcx`, among
/// its first instructions.
fn reads_props(image: &Image, start: usize) -> bool {
    let Some(body) = code::function(image, start) else { return false };
    let read: BTreeSet<usize> = body
        .iter()
        .take(32)
        .filter(|instruction| {
            matches!(instruction.mnemonic(), Mnemonic::Mov | Mnemonic::Cmp)
                && (0..instruction.op_count()).any(|operand| instruction.op_kind(operand) == OpKind::Memory)
                && instruction.memory_base() == Register::RCX
                && instruction.memory_index() == Register::None
        })
        .map(|instruction| instruction.memory_displacement64() as usize)
        .collect();
    PROPS.iter().any(|offsets| offsets.iter().all(|offset| read.contains(offset)))
}

fn find_render(image: &Image) -> Site {
    let [frame] = frames(image)[..] else {
        return Err(format!("found {} hover bar frames, not 1", frames(image).len()));
    };
    // 2498 tail-jumps from the render to the Delete-only bar, which builds
    // the frame too; only the render reads the pop-up and Delete-only flags.
    let renders: Vec<usize> = callers(image, frame)
        .into_iter()
        .filter(|&caller| loads_template(image, caller) && reads_props(image, caller))
        .collect();
    match renders[..] {
        [render] => Ok(render),
        _ => Err(format!("found {} hover bar renders, not 1", renders.len())),
    }
}

/// Whether `function` makes the extra buttons: it tests `shift` (`r8b`)
/// among its first instructions, then stores the kinds 2 to 7 as bytes two
/// apart, each followed by its condition.
fn makes_buttons(image: &Image, function: usize) -> bool {
    let Some(body) = code::function(image, function) else { return false };
    let tests_shift = body.iter().take(24).any(|instruction| {
        instruction.code() == Code::Test_rm8_r8
            && instruction.op0_register() == Register::R8L
            && instruction.op1_register() == Register::R8L
    });
    let kinds: Vec<(Register, u64, u8)> = body
        .iter()
        .take(80)
        .filter(|instruction| {
            instruction.code() == Code::Mov_rm8_imm8 && instruction.memory_index() == Register::None && instruction.immediate8() <= 7
        })
        .map(|instruction: &Instruction| (instruction.memory_base(), instruction.memory_displacement64(), instruction.immediate8()))
        .collect();
    let pairs = kinds.windows(6).any(|run| {
        run.iter().enumerate().all(|(k, &(base, displacement, kind))| {
            base == run[0].0 && kind as usize == k + 2 && displacement == run[0].1 + 2 * k as u64
        })
    });
    tests_shift && pairs
}

/// A function this small only passes its arguments on (2.0.101652 calls the
/// render from the row through two such wrappers).
const WRAPPER: usize = 0x100;

/// The functions that call the render: its callers and, through wrappers,
/// theirs, up to three calls away.
fn render_callers(image: &Image, render: usize) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let mut frontier = vec![render];
    for _ in 0..3 {
        let mut next = Vec::new();
        for function in frontier {
            for caller in callers(image, function) {
                if !found.insert(caller) {
                    continue;
                }
                if image.function(caller).is_some_and(|(start, end)| end - start <= WRAPPER) {
                    next.push(caller);
                }
            }
        }
        frontier = next;
    }
    found
}

fn find_buttons(image: &Image, render: usize) -> Site {
    let mut seen = BTreeSet::new();
    let mut frontier: Vec<usize> = render_callers(image, render).into_iter().collect();
    let mut found = BTreeSet::new();
    for _ in 0..2 {
        let mut next = Vec::new();
        for function in frontier {
            for target in code::call_targets(image, function).unwrap_or_default() {
                if seen.insert(target) {
                    if makes_buttons(image, target) {
                        found.insert(target);
                    }
                    next.push(target);
                }
            }
        }
        frontier = next;
    }
    match found.into_iter().collect::<Vec<_>>()[..] {
        [one] => Ok(one),
        ref other => Err(format!("found {} functions making the hover bar's extra buttons, not 1", other.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    let render = find_render(image);
    let buttons = match &render {
        Ok(render) => find_buttons(image, *render),
        Err(_) => Err("needs the hover bar render".into()),
    };
    vec![render, buttons]
}

/// The code at the cached sites. The cache is of this very build, so the
/// render is not looked for again among the frame's callers.
fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if !loads_template(image, sites[0]) || !reads_props(image, sites[0]) {
        return Err("the hover bar render changed".into());
    }
    if !makes_buttons(image, sites[1]) {
        return Err("the hover bar's extra buttons changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the detour
    // has its signature.
    let original = unsafe { protoncord_hook::hook(image, sites[1], protoncord_hook::detour!(buttons_detour, 5))? };
    // SAFETY: the trampoline runs the original.
    let _ = BUTTONS.set(unsafe { std::mem::transmute::<usize, Buttons>(original) });
    Ok(())
}

/// Phoenix's maker of the extra buttons; `shift` is true while a plugin
/// asks for Shift's buttons.
unsafe extern "C" fn buttons_detour(out: usize, permissions: usize, shift: usize, copy_id: usize, bookmark: usize) -> usize {
    let original = *BUTTONS.get().expect("installed");
    let shift = if SHOW_ALL.load(Ordering::Acquire) {
        if shift & 0xff == 0 && !SHOWN.swap(true, Ordering::AcqRel) {
            crate::log("hover-bar", "INFO", "the hover bar shows its extra buttons without Shift");
        }
        (shift & !0xff) | 1
    } else {
        shift
    };
    // SAFETY: Phoenix's own call, passed on.
    unsafe { original(out, permissions, shift, copy_id, bookmark) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finds the render and the extra buttons in the installed Phoenix and
    /// in every kept build.
    #[test]
    fn finds_the_hover_bar_on_every_windows_build() {
        let mut builds: Vec<(String, std::path::PathBuf)> = Vec::new();
        let older = protoncord_hook::builds::windows_history().into_iter().map(|(version, path)| (format!("win-x64/{version}"), path));
        let installed = protoncord_hook::location::installed().filter(|path| path.is_file()).map(|path| ("installed".to_owned(), path));
        for (target, path) in protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(older).chain(installed) {
            if !builds.iter().any(|(_, other)| *other == path) {
                builds.push((target, path));
            }
        }
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: hover bar render {:x}, extra buttons {:x}", sites[0] - image.base(), sites[1] - image.base());
        }
    }
}
