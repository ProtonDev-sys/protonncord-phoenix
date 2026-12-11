//! Opens the account's own encrypted messages in Phoenix's message editor.
//!
//! When a message's editor opens, Phoenix asks one function for the text it
//! starts with. For a message of text that is its content, so the editor of
//! an encrypted message would hold its envelope. This hook swaps the envelope
//! for what the encrypting plugin opens it to. Saving the editor's text then
//! passes the edit gate (see `crate::send`), which seals it again.
//!
//! Only the account's own messages in protected conversations are opened:
//! anywhere else the gates would let the editor's text leave as it is.

use crate::{code, log, policy, projection, send, sites::Site};
use iced_x86::{Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern};
use std::sync::OnceLock;
use zeroize::Zeroizing;

/// The function's choice between a message of components and one of text:
/// nothing else in Phoenix tests that flag of a message in `rdx`.
// test byte ptr [rdx+0x201], 0x80 (V1) or [rdx+0x211], 0x80 (V2)
pub(crate) const COMPONENTS_TEST: Pattern = Pattern::new("F6 82 01 02 00 00 80");
pub(crate) const COMPONENTS_TEST_V2: Pattern = Pattern::new("F6 82 11 02 00 00 80");
const COMPONENTS: u64 = 0x80;
/// Where a `String` keeps its length.
const LENGTH: usize = 0x10;

type Function = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;

static ORIGINAL: OnceLock<Function> = OnceLock::new();

/// Whether `function` is `fn(out: &mut String, message: &Message)`, as the
/// hook relies on: before it calls anything it keeps `out` and tests the
/// message's components flag, and it formats the message's content and moves
/// a `String` into `out`.
fn editable_at(image: &Image, function: usize) -> bool {
    if image.function(function).is_none_or(|(start, _)| start != function) {
        return false;
    }
    let Some(body) = code::function(image, function) else {
        return false;
    };
    let immediate = |instruction: &iced_x86::Instruction| instruction.try_immediate(1).ok();
    let head = || body.iter().take_while(|instruction| instruction.mnemonic() != Mnemonic::Call);
    let keeps_out = head().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_register() == Register::RSI
            && instruction.op1_register() == Register::RCX
    });
    let matches_layout = |layout: &projection::MessageLayout| {
        let tests_flag = head().any(|instruction| {
            instruction.mnemonic() == Mnemonic::Test
                && code::displacement(instruction, Register::RDX) == Some(layout.flags + 1)
                && immediate(instruction) == Some(COMPONENTS)
        });
        let formats_content = body.iter().any(|instruction| {
            instruction.mnemonic() == Mnemonic::Add
                && instruction.op0_register() == Register::RDX
                && immediate(instruction) == Some(layout.content as u64)
        });
        tests_flag && formats_content
    };
    let writes_out = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Memory
            && code::displacement(instruction, Register::RSI) == Some(LENGTH)
    });
    keeps_out
        && (matches_layout(&projection::LAYOUT_V1) || matches_layout(&projection::LAYOUT_V2))
        && writes_out
}

/// The function that gives a message's editor its text.
pub(crate) fn find(image: &Image) -> Site {
    let mut found: Vec<usize> = image
        .scan(COMPONENTS_TEST)
        .into_iter()
        .chain(image.scan(COMPONENTS_TEST_V2))
        .filter_map(|site| image.function(site).map(|(start, _)| start))
        .filter(|&function| editable_at(image, function))
        .collect();
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        [] => Err("this Phoenix build has no known editable text of a message".into()),
        _ => Err(format!("editable text of a message: {} candidates", found.len())),
    }
}

pub(crate) fn plan(image: &Image, site: &Site) -> Result<usize, String> {
    let function = site.clone()?;
    if !editable_at(image, function) {
        return Err("the editable text of a message changed".into());
    }
    Ok(function)
}

/// Hooks the function.
///
/// # Safety
/// No thread may run it: call it before Phoenix's entry point.
pub(crate) unsafe fn install(image: &Image, function: usize) -> Result<(), String> {
    // SAFETY: forwarded from the caller; the detour has the function's ABI.
    unsafe {
        let original = protoncord_hook::hook(image, function, protoncord_hook::detour!(editable_text, 4))?;
        let _ = ORIGINAL.set(std::mem::transmute::<usize, Function>(original));
    }
    Ok(())
}

unsafe extern "C" fn editable_text(out: usize, message: usize, c: usize, d: usize) -> usize {
    let original = ORIGINAL.get().expect("installed before use");
    // SAFETY: forwards the original arguments.
    let result = unsafe { original(out, message, c, d) };
    let _ = std::panic::catch_unwind(|| open(out, message));
    result
}

/// Swaps the envelope Phoenix wrote to the `String` at `out` for the text
/// the encrypting plugin opens it to, if it is the account's own message
/// `message` in a protected conversation.
fn open(out: usize, message: usize) {
    let Some((capacity, pointer, _)) = send::string_at(out) else {
        return;
    };
    let Some(envelope) = send::text_at(out).filter(|text| send::looks_encrypted(text)) else {
        return;
    };
    // SAFETY: Phoenix passed the function a live message, and it is not
    // used past this call.
    let Some((channel, id, author, content)) = (unsafe { projection::message_text(message as *const u8) }) else {
        return;
    };
    // The text must be the message's own: anything else was made from a
    // layout this hook does not know.
    if content != envelope.as_bytes() {
        return;
    }
    let Some(account) = send::sender(channel) else {
        return;
    };
    if author != account || policy::try_is_protected(account, channel) != Some(true) {
        return;
    }
    let Some(text) = send::editable(account, channel, id, &envelope).map(Zeroizing::new) else {
        return log(
            "editing",
            "WARN",
            "an encrypted message could not be opened for editing: its editor holds the envelope",
        );
    };
    // The text replaces the envelope in the buffer Phoenix allocated, which
    // only Phoenix's allocator may resize.
    if text.len() > capacity {
        return log("editing", "WARN", "an encrypted message's text does not fit its editor's buffer");
    }
    // SAFETY: `pointer` is the buffer of `capacity` bytes of the `String`
    // this thread was just given, and `text` fits it.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), pointer as *mut u8, text.len());
        ((out + LENGTH) as *mut usize).write(text.len());
    }
    log("editing", "INFO", "opened an encrypted message for editing");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_is_the_components_flag_test() {
        // test byte ptr [rdx+0x201], 0x80 (V1) and [rdx+0x211], 0x80 (V2)
        let code_v1 = [0xF6, 0x82, 0x01, 0x02, 0x00, 0x00, 0x80];
        assert!(COMPONENTS_TEST.matches(&code_v1));
        let ins_v1 = code::instructions(&code_v1, 0x1000).next().unwrap();
        assert_eq!(ins_v1.mnemonic(), Mnemonic::Test);
        assert_eq!(code::displacement(&ins_v1, Register::RDX), Some(projection::LAYOUT_V1.flags + 1));
        assert_eq!(ins_v1.try_immediate(1).ok(), Some(COMPONENTS));

        let code_v2 = [0xF6, 0x82, 0x11, 0x02, 0x00, 0x00, 0x80];
        assert!(COMPONENTS_TEST_V2.matches(&code_v2));
        let ins_v2 = code::instructions(&code_v2, 0x1000).next().unwrap();
        assert_eq!(ins_v2.mnemonic(), Mnemonic::Test);
        assert_eq!(code::displacement(&ins_v2, Register::RDX), Some(projection::LAYOUT_V2.flags + 1));
        assert_eq!(ins_v2.try_immediate(1).ok(), Some(COMPONENTS));
    }
}
