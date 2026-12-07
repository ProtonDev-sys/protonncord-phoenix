//! `no-f1`: F1 does not open Discord's help, as Vencord's NoF1 does.
//!
//! Phoenix's keybindings are a static table of entries: the action's name,
//! the function that makes the action, the keys on Windows, the keys on a
//! Mac, then the context. `TOGGLE_HELP` (listed once or twice, by context)
//! has `mod+shift+h` and `f1`, and no other entry has F1, so F1 does nothing in Phoenix but open the help
//! centre. The tweak checks that this is still so.
//!
//! GPUI's message loop hands each key press to the window's key handler
//! before translating or dispatching it: after `PeekMessageW`, a message
//! that is `WM_KEYDOWN` or `WM_SYSKEYDOWN` (`and eax, !4; cmp eax, 0x100`)
//! goes to `fn(window_state + 0x10, wparam, lparam)`, which answers in
//! `al` and `rdx`; `al == 1` with `rdx == 0` means it took the key, and the
//! loop drops the message. While a plugin asks, F1 is answered that way
//! without reaching the handler. `mod+shift+h` still opens help.
//!
//! The same hook serves `composer::type_text`. A key press that the host
//! posts with `FOCUS_PRESS` as its `lparam` goes to the handler, which
//! notes the handler's answer and then answers it as taken. Outside a text
//! field, Phoenix moves the focus to the message box and types the key's
//! letter there itself, and the handler answers taken. In the message box,
//! the handler leaves the key to be translated into a character. Answering
//! taken stops that, so nothing is typed.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

/// The keybinding whose F1 is taken away.
const HELP: &[u8] = b"TOGGLE_HELP";
const F1: &[u8] = b"f1";
/// `and eax, !4; cmp eax, WM_KEYDOWN`: the message loop's test for a key press.
pub(crate) const KEY_TEST: Pattern = Pattern::new("83 E0 FB 3D 00 01 00 00");
/// `add rcx, 0x10; call`: the call of the key handler after the test (older
/// builds where the message loop calls the window key handler directly).
const HANDLER_CALL: Pattern = Pattern::new("48 83 C1 10 E8");
/// `mov eax, [rdx + 8]`: loads `MSG.message` right before [`KEY_TEST`] in
/// builds where the message loop delegates key dispatch to a `fn(state, &MSG) -> bool`.
const MSG_LOAD: [u8; 3] = [0x8B, 0x42, 0x08];

pub(crate) const TWEAK: Tweak = Tweak {
    title: "No F1",
    sites: &["key_down_handler", "keybinding_help", "key_down_test"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_NO_F1,
    feature: "client.no-f1",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

/// The key and `lparam` of the press that moves the focus to the message
/// box: Q, which no keybinding uses, with its scan code, and a mark in the
/// high half that no key press from Windows has.
pub(crate) const FOCUS_KEY: usize = 0x51;
pub(crate) const FOCUS_PRESS: isize = (0x5043_4B59 << 32) | (0x10 << 16) | 1;

/// How Phoenix answered the last focus press: 0 not yet, 1 it took it, 2
/// it left it.
static FOCUS_ANSWER: AtomicU8 = AtomicU8::new(0);

/// 1 while a plugin asks.
static ON: AtomicU8 = AtomicU8::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandlerKind {
    /// `fn(window_state + 0x10, wparam, lparam) -> (al, rdx)` called directly
    /// from the message loop after [`KEY_TEST`].
    Direct,
    /// `fn(state, msg: *const MSG) -> bool` whose prologue tests `MSG.message`
    /// with [`KEY_TEST`] and returns `true` when the key was handled.
    MessageLoop,
}

fn find(image: &Image) -> Vec<Site> {
    let mut found: Vec<(HandlerKind, usize, usize)> = image
        .scan(KEY_TEST)
        .into_iter()
        .filter_map(|test| classify_test(image, test).map(|(kind, handler)| (kind, handler, test)))
        .collect();
    // Multiple message-loop iterations in older builds call the same handler;
    // keep the first test per distinct handler.
    let mut unique: Vec<(HandlerKind, usize, usize)> = Vec::new();
    for entry in found.drain(..) {
        if !unique.iter().any(|existing| existing.1 == entry.1) {
            unique.push(entry);
        }
    }
    let (handler, test) = match unique[..] {
        [(_, handler, test)] => (Ok(handler), Ok(test)),
        ref list => {
            let err = format!("found {} key tests in a message loop, not 1", list.len());
            (Err(err.clone()), Err(err))
        }
    };
    // Some builds list help twice (one per context); the first is checked.
    let help = help_entries(image).first().copied().ok_or_else(|| "found no help keybinding with F1".into());
    vec![handler, help, test]
}

/// Identifies the key handler associated with the [`KEY_TEST`] at `test`.
fn classify_test(image: &Image, test: usize) -> Option<(HandlerKind, usize)> {
    if !followed_by_jne(image, test) {
        return None;
    }
    if let Some(handler) = handler_after(image, test) {
        return Some((HandlerKind::Direct, handler));
    }
    msg_handler_of(image, test).map(|handler| (HandlerKind::MessageLoop, handler))
}

fn followed_by_jne(image: &Image, test: usize) -> bool {
    let after = test + KEY_TEST.span();
    image.read(after, 1) == Some(&[0x75]) || image.read(after, 2) == Some(&[0x0F, 0x85])
}

/// The function the first `add rcx, 0x10; call` after the key test calls.
fn handler_after(image: &Image, test: usize) -> Option<usize> {
    let after = test + KEY_TEST.span();
    let call = HANDLER_CALL.find_in(image.read(after, 0x60)?).first().map(|at| after + at)?;
    let target = image.rel32(call + HANDLER_CALL.span())?;
    (image.function(target)?.0 == target).then_some(target)
}

/// The enclosing `fn(state, msg: *const MSG) -> bool` when [`KEY_TEST`] sits
/// right after `mov eax, [rdx + 8]` near the function's entry.
fn msg_handler_of(image: &Image, test: usize) -> Option<usize> {
    let prev = test.checked_sub(MSG_LOAD.len())?;
    if image.read(prev, MSG_LOAD.len()) != Some(&MSG_LOAD) {
        return None;
    }
    let (start, _) = image.function(test)?;
    (test - start < 0x60).then_some(start)
}

/// The `&str` at `at`: a pointer, then a length.
fn text(image: &Image, at: usize) -> Option<&[u8]> {
    let (pointer, length) = (image.read_usize(at)?, image.read_usize(at + 8)?);
    if length > 256 {
        return None;
    }
    image.read(pointer, length)
}

/// Whether the keybinding entry at `entry` is help's, with F1 among its
/// Windows keys.
fn is_help_with_f1(image: &Image, entry: usize) -> bool {
    if text(image, entry) != Some(HELP) {
        return false;
    }
    // The name (two words) and the action's maker (one), then the keys: a
    // slice of `&str`.
    let (Some(keys), Some(count)) = (image.read_usize(entry + 0x18), image.read_usize(entry + 0x20)) else {
        return false;
    };
    count <= 8 && (0..count).any(|index| text(image, keys + index * 16) == Some(F1))
}

fn help_entries(image: &Image) -> Vec<usize> {
    let names: Vec<[u8; 8]> = image.find_data(HELP).into_iter().map(usize::to_le_bytes).collect();
    let needles: Vec<&[u8]> = names.iter().map(|bytes| &bytes[..]).collect();
    let mut entries: Vec<usize> = image
        .find_data_all(&needles)
        .into_iter()
        .flatten()
        .filter(|&entry| is_help_with_f1(image, entry))
        .collect();
    entries.sort_unstable();
    entries.dedup();
    entries
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[handler, help, test] = sites else {
        return Err("No F1 needs three sites".into());
    };
    if !image.is_code(test)
        || !image.read(test, KEY_TEST.span()).is_some_and(|code| KEY_TEST.matches(code))
        || classify_test(image, test).is_none_or(|(_, found)| found != handler)
    {
        return Err("the message loop's key handler changed".into());
    }
    if !is_help_with_f1(image, help) {
        return Err("F1 no longer opens help".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let (kind, _) = classify_test(image, sites[2]).ok_or("the message loop's key handler changed")?;
    let detour = match kind {
        HandlerKind::Direct => key_down_entry as *const () as usize,
        HandlerKind::MessageLoop => msg_key_down_entry as *const () as usize,
    };
    // SAFETY: the caller guarantees no thread runs the handler; the stub
    // keeps its arguments for the original.
    let original = unsafe { protoncord_hook::hook(image, sites[0], detour)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// Whether the key handler is hooked, so `FOCUS_PRESS` works.
pub(crate) fn installed() -> bool {
    ORIGINAL.load(Ordering::Acquire) != 0
}

/// Forgets the answer to the last focus press, before posting another.
pub(crate) fn forget_focus_answer() {
    FOCUS_ANSWER.store(0, Ordering::Release);
}

/// Whether Phoenix took the last focus press, once it has answered: taken,
/// it typed the key's letter in the message box.
pub(crate) fn focus_answer() -> Option<bool> {
    match FOCUS_ANSWER.load(Ordering::Acquire) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Called by the stub with the handler's answer to a focus press.
extern "C" fn noted(taken: u32, rest: usize) {
    FOCUS_ANSWER.store(if taken == 1 && rest == 0 { 1 } else { 2 }, Ordering::Release);
}

/// Answers F1 as taken while a plugin asks, so the loop drops it. Runs the
/// host's focus press through the handler and then answers it as taken.
/// Otherwise continues into the handler with its arguments untouched.
#[unsafe(naked)]
unsafe extern "C" fn key_down_entry() {
    std::arch::naked_asm!(
        "mov rax, {mark}",
        "cmp r8, rax",
        "je 3f",
        "cmp byte ptr [rip + {on}], 0",
        "je 2f",
        "cmp rdx, 0x70",
        "jne 2f",
        "sub rsp, 0x28",
        "call {kept}",
        "add rsp, 0x28",
        "mov eax, 1",
        "xor edx, edx",
        "ret",
        "2:",
        "jmp qword ptr [rip + {original}]",
        "3:",
        "sub rsp, 0x28",
        "call qword ptr [rip + {original}]",
        "movzx ecx, al",
        "call {noted}",
        "add rsp, 0x28",
        "mov eax, 1",
        "xor edx, edx",
        "ret",
        mark = const FOCUS_PRESS,
        noted = sym noted,
        on = sym ON,
        kept = sym kept_f1,
        original = sym ORIGINAL,
    )
}

/// Detour for `fn(state, msg: *const MSG) -> bool` on builds where key
/// dispatch is wrapped in a message-loop helper. Reads `MSG.message` (+0x08),
/// `MSG.wParam` (+0x10), and `MSG.lParam` (+0x18), answering `true` (`al = 1`)
/// for suppressed F1 presses and host focus presses.
#[unsafe(naked)]
unsafe extern "C" fn msg_key_down_entry() {
    std::arch::naked_asm!(
        "test rdx, rdx",
        "jz 2f",
        "mov eax, dword ptr [rdx + 8]",
        "and eax, -5",
        "cmp eax, 0x100",
        "jne 2f",
        "mov rax, {mark}",
        "cmp qword ptr [rdx + 0x18], rax",
        "je 3f",
        "cmp byte ptr [rip + {on}], 0",
        "je 2f",
        "cmp qword ptr [rdx + 0x10], 0x70",
        "jne 2f",
        "sub rsp, 0x28",
        "call {kept}",
        "add rsp, 0x28",
        "mov eax, 1",
        "ret",
        "2:",
        "jmp qword ptr [rip + {original}]",
        "3:",
        "sub rsp, 0x28",
        "call qword ptr [rip + {original}]",
        "movzx ecx, al",
        "xor edx, edx",
        "call {noted}",
        "add rsp, 0x28",
        "mov eax, 1",
        "ret",
        mark = const FOCUS_PRESS,
        noted = sym noted,
        on = sym ON,
        kept = sym kept_f1,
        original = sym ORIGINAL,
    )
}

extern "C" fn kept_f1() {
    let _ = std::panic::catch_unwind(|| crate::log("client", "INFO", "kept F1 from opening help"));
}

fn apply(value: Option<&str>) {
    ON.store(u8::from(value.is_some()), Ordering::Relaxed);
}
