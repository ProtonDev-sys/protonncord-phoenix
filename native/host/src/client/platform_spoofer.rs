//! `platform`: Discord tells its servers it is another platform, so others
//! see the account on mobile, the web or a console, as Equicord's
//! PlatformSpoofer does.
//!
//! The client properties Phoenix sends when it connects (and in each
//! request's `X-Super-Properties`) are built by one function, which makes
//! `os` (`"Windows"`) and then `browser` (`lea rdx, ["Discord Client"];
//! ...; call from`) with `String::from(&str)`.
//! The tweak hooks that `String::from` and, while a plugin asks, gives it
//! the platform's text instead when it is called from those two places.
//! Phoenix builds the properties when it connects, so a change shows from
//! its next connection.
//!
//! Since 2.0.101652 those `String::from`s are inlined. The os is asked of
//! a small function (`fn(Os) -> &'static str`, its first text `"Windows"`)
//! and copied; `"Discord Client"` is allocated (`mov edx, 14; ...; call`)
//! and written with two immediates (`"d Client"` at +6, `"Discord "` at
//! +0), then given its length (`mov qword ptr [frame], 14`). There the
//! tweak sends that one call of the os function to a stub of its own, makes
//! the allocation 16 bytes, and, while a plugin asks, writes the
//! platform's browser into the immediates, the second's offset and the
//! length.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use iced_x86::{Code, FlowControl, Instruction, OpKind, Register};
use protoncord_hook::Image;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicU8, AtomicUsize, Ordering},
};

const BROWSER: &[u8] = b"Discord Client";
/// How far after loading the text the call that copies it may be.
const CALL_WITHIN: usize = 0x20;
/// How far before the browser's copy the os property's may be.
const OS_BEFORE: usize = 0x40;
/// The inlined browser's two immediates: its last and first eight bytes.
const BROWSER_TAIL: &[u8; 8] = b"d Client";
const BROWSER_HEAD: &[u8; 8] = b"Discord ";
/// What the inlined browser allocates, and what the tweak makes it: room
/// for the longest platform's browser.
const BROWSER_ROOM: u32 = 16;
/// How far before the inlined browser the os function's call may be.
const OS_BEFORE_INLINE: usize = 0x100;
/// The os function's first text.
const WINDOWS: &[u8] = b"Windows";

/// Each platform's `browser` and `os`, as Equicord's PlatformSpoofer sends
/// them.
const PLATFORMS: &[(&str, &str, &str)] = &[
    ("web", "Discord Web", "Windows"),
    ("android", "Discord Android", "Android"),
    ("ios", "Discord iOS", "iOS"),
    ("xbox", "Discord Embedded", "Xbox"),
    ("playstation", "Discord Embedded", "Playstation"),
    ("vr", "Discord VR", "Windows"),
];

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Platform",
    sites: &["string_from", "browser_property", "os_property"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_PLATFORM,
    feature: "client.platform",
    permission: "discord:requests",
    tweak: &TWEAK,
    accepts,
    apply,
};

static ON: AtomicU8 = AtomicU8::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The return addresses of the two calls.
static BROWSER_RETURN: AtomicUsize = AtomicUsize::new(0);
static OS_RETURN: AtomicUsize = AtomicUsize::new(0);
/// The platform's texts, `&'static str`s from `PLATFORMS`.
static BROWSER_TEXT: AtomicUsize = AtomicUsize::new(0);
static BROWSER_LEN: AtomicUsize = AtomicUsize::new(0);
static OS_TEXT: AtomicUsize = AtomicUsize::new(0);
static OS_LEN: AtomicUsize = AtomicUsize::new(0);
/// The inlined browser's immediates, once installed (2.0.101652 on).
static INLINE: Mutex<Option<Inline>> = Mutex::new(None);

/// Where the inlined browser's text and length are written: each the
/// address of an immediate or displacement in the code.
#[derive(Clone, Copy)]
struct Inline {
    /// `mov edx, 14`'s: the allocation's size.
    size: usize,
    /// The `mov r64, "d Client"`'s, and its store's `+6`.
    tail: usize,
    tail_at: usize,
    /// The `mov r64, "Discord "`'s.
    head: usize,
    /// The `mov qword ptr [frame], 14`'s.
    length: usize,
}

/// The `String::from` calls that copy the browser property, as
/// `(call, target)`: the first call after a load of `"Discord Client"`.
fn browser_copies(image: &Image) -> Vec<(usize, usize)> {
    let mut found: Vec<(usize, usize)> = image
        .lea_references(&image.find_data(BROWSER))
        .into_iter()
        .filter_map(|(_, lea)| {
            let code = image.read(lea + 7, CALL_WITHIN)?;
            let at = code.iter().position(|&byte| byte == 0xe8)?;
            let call = lea + 7 + at;
            Some((call, image.call_target(call)?))
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The call that copies the os property: the last call to the same
/// `String::from` before the browser's, in the same function.
fn os_copy(image: &Image, browser: usize, from: usize) -> Option<usize> {
    let (start, _) = image.function(browser)?;
    let before = browser.checked_sub(OS_BEFORE)?.max(start);
    (before..browser).rev().find(|&call| image.read(call, 1) == Some(&[0xe8]) && image.call_target(call) == Some(from))
}

/// The inlined browsers: each the address of its `mov r64, "d Client"`.
fn inline_browsers(image: &Image) -> Vec<usize> {
    let mut found: Vec<usize> = image
        .find_code_bytes(BROWSER_TAIL)
        .into_iter()
        .filter_map(|immediate| immediate.checked_sub(2))
        .filter(|&at| plan_inline(image, at).is_some())
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The inlined browser whose `mov r64, "d Client"` is at `at`: the text's
/// two immediates and their stores (`+6` and `+0` of one register), the
/// length stored just after, and the allocation's size given to the last
/// call before.
fn plan_inline(image: &Image, at: usize) -> Option<Inline> {
    let (start, _) = image.function(at)?;
    let body = crate::code::function(image, start)?;
    let index = body.iter().position(|ins| ins.ip() as usize == at)?;
    let text = |ins: &Instruction, value: &[u8; 8]| {
        (ins.code() == Code::Mov_r64_imm64 && ins.immediate64() == u64::from_le_bytes(*value)).then(|| ins.op0_register())
    };
    let stores = |ins: &Instruction, from: Register, displacement: u64| {
        ins.code() == Code::Mov_rm64_r64
            && ins.op0_kind() == OpKind::Memory
            && ins.op1_register() == from
            && ins.memory_index() == Register::None
            && ins.memory_displacement64() == displacement
    };
    let block = body.get(index..index + 4)?;
    let tail_from = text(&block[0], BROWSER_TAIL)?;
    let tail_store = block[1..].iter().find(|ins| stores(ins, tail_from, (BROWSER.len() - 8) as u64))?;
    let head = block[1..].iter().find(|ins| text(ins, BROWSER_HEAD).is_some())?;
    let head_store = block[1..].iter().find(|ins| stores(ins, head.op0_register(), 0))?;
    if tail_store.memory_base() != head_store.memory_base() || tail_store.memory_displ_size() != 1 {
        return None;
    }
    let length = body[index + 4..].iter().take(4).find(|ins| {
        ins.code() == Code::Mov_rm64_imm32 && ins.op0_kind() == OpKind::Memory && ins.immediate32to64() == BROWSER.len() as i64
    })?;
    let call = body[..index].iter().rev().take(12).position(|ins| ins.flow_control() == FlowControl::Call)?;
    let size = body[..index - 1 - call].iter().rev().take(8).find(|ins| {
        ins.op0_kind() == OpKind::Register && matches!(ins.op0_register(), Register::EDX | Register::RDX)
    })?;
    if size.code() != Code::Mov_r32_imm32 || size.immediate32() != BROWSER.len() as u32 {
        return None;
    }
    let end = |ins: &Instruction| ins.ip() as usize + ins.len();
    let plan = Inline {
        size: end(size) - 4,
        tail: end(&block[0]) - 8,
        tail_at: end(tail_store) - 1,
        head: end(head) - 8,
        length: end(length) - 4,
    };
    // The bytes are where the instructions say.
    (image.read(plan.tail, 8)? == BROWSER_TAIL
        && image.read(plan.head, 8)? == BROWSER_HEAD
        && image.read(plan.tail_at, 1)? == [(BROWSER.len() - 8) as u8]
        && image.read_u32(plan.size)? == BROWSER.len() as u32
        && image.read_u32(plan.length)? == BROWSER.len() as u32)
        .then_some(plan)
}

/// Whether `function` is the os function: before any call, it returns
/// `"Windows"` (`lea rax, ["Windows"]; ret`). It has no unwind entry, so
/// it is read from its address on.
fn names_os(image: &Image, function: usize) -> bool {
    let Some(code) = image.read(function, 0x80) else {
        return false;
    };
    let body: Vec<Instruction> = crate::code::instructions(code, function)
        .take_while(|ins| ins.flow_control() != FlowControl::Call)
        .collect();
    body.windows(2).any(|pair| {
        pair[0].code() == Code::Lea_r64_m
            && pair[0].op0_register() == Register::RAX
            && pair[0].is_ip_rel_memory_operand()
            && image.read(pair[0].ip_rel_memory_address() as usize, WINDOWS.len()) == Some(WINDOWS)
            && pair[1].flow_control() == FlowControl::Return
    })
}

/// The call of the os function, the last before the inlined browser.
fn os_call_inline(image: &Image, browser: usize) -> Option<usize> {
    let (start, _) = image.function(browser)?;
    let body = crate::code::function(image, start)?;
    let from = browser.checked_sub(OS_BEFORE_INLINE)?;
    body.iter()
        .rev()
        .skip_while(|ins| ins.ip() as usize >= browser)
        .take_while(|ins| ins.ip() as usize >= from)
        .filter(|ins| ins.code() == Code::Call_rel32_64)
        .map(|ins| ins.ip() as usize)
        .find(|&call| image.call_target(call).is_some_and(|os| names_os(image, os)))
}

fn find(image: &Image) -> Vec<Site> {
    let copies = browser_copies(image);
    let inline = inline_browsers(image);
    let fail = |why: String| vec![Err(why.clone()), Err(why.clone()), Err(why)];
    match (&copies[..], &inline[..]) {
        ([(browser, from)], []) => match os_copy(image, *browser, *from) {
            Some(os) => vec![Ok(*from), Ok(browser + 5), Ok(os + 5)],
            None => fail("the os property is not copied just before the browser property".to_owned()),
        },
        ([], [browser]) => match os_call_inline(image, *browser) {
            Some(os) => vec![Ok(image.call_target(os).unwrap_or_default()), Ok(*browser), Ok(os + 5)],
            None => fail("the os is not named just before the browser property".to_owned()),
        },
        _ => fail(format!("found {} copies of the browser property, not 1", copies.len() + inline.len())),
    }
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if plan_inline(image, sites[1]).is_some() {
        if image.call_target(sites[2] - 5) != Some(sites[0]) || !names_os(image, sites[0]) {
            return Err("the os is no longer named there".into());
        }
        return Ok(());
    }
    for &after in &sites[1..] {
        if image.call_target(after - 5) != Some(sites[0]) {
            return Err("the client properties are no longer copied there".into());
        }
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    if let Some(inline) = plan_inline(image, sites[1]) {
        ORIGINAL.store(sites[0], Ordering::Release);
        // SAFETY: the caller guarantees no thread runs the builder. The
        // allocation only grows, for good: the text written into it never
        // passes its end, whichever platform's is being written.
        unsafe {
            image.patch(inline.size, &BROWSER_ROOM.to_le_bytes())?;
            protoncord_hook::hook::redirect_call(image, sites[2] - 5, os_name_entry as *const () as usize)?;
        }
        *INLINE.lock().unwrap_or_else(PoisonError::into_inner) = Some(inline);
        if let Some(browser) = chosen_browser() {
            write_browser(image, &inline, Some(browser));
        }
        return Ok(());
    }
    BROWSER_RETURN.store(sites[1], Ordering::Relaxed);
    OS_RETURN.store(sites[2], Ordering::Relaxed);
    // SAFETY: the caller guarantees no thread runs the function; the stub
    // changes only the text it is given, from those two places.
    let original = unsafe { protoncord_hook::hook(image, sites[0], string_from_entry as *const () as usize)? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// From the browser or os property's place, while a plugin asks, copies
/// the platform's text instead (`rdx`, `r8`).
#[unsafe(naked)]
unsafe extern "C" fn string_from_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {on}], 0",
        "je 2f",
        "mov rax, [rsp]",
        "cmp rax, [rip + {os_return}]",
        "jne 1f",
        "mov rdx, [rip + {os_text}]",
        "mov r8, [rip + {os_len}]",
        "jmp 2f",
        "1:",
        "cmp rax, [rip + {browser_return}]",
        "jne 2f",
        "mov rdx, [rip + {browser_text}]",
        "mov r8, [rip + {browser_len}]",
        "push rcx",
        "push rdx",
        "push r8",
        "sub rsp, 0x20",
        "call {told}",
        "add rsp, 0x20",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "2:",
        "jmp qword ptr [rip + {original}]",
        on = sym ON,
        os_return = sym OS_RETURN,
        os_text = sym OS_TEXT,
        os_len = sym OS_LEN,
        browser_return = sym BROWSER_RETURN,
        browser_text = sym BROWSER_TEXT,
        browser_len = sym BROWSER_LEN,
        told = sym told_platform,
        original = sym ORIGINAL,
    )
}

/// 2.0.101652 on: the os function's call in the client properties, while
/// a plugin asks, names the platform's os instead (`rax`, `rdx`: a `&str`).
#[unsafe(naked)]
unsafe extern "C" fn os_name_entry() {
    std::arch::naked_asm!(
        "cmp byte ptr [rip + {on}], 0",
        "je 2f",
        "sub rsp, 0x28",
        "call {told}",
        "add rsp, 0x28",
        "mov rax, [rip + {os_text}]",
        "mov rdx, [rip + {os_len}]",
        "ret",
        "2:",
        "jmp qword ptr [rip + {original}]",
        on = sym ON,
        told = sym told_platform,
        os_text = sym OS_TEXT,
        os_len = sym OS_LEN,
        original = sym ORIGINAL,
    )
}

/// The browser a plugin asked for, if one is on.
fn chosen_browser() -> Option<&'static str> {
    if ON.load(Ordering::Acquire) == 0 {
        return None;
    }
    let text = BROWSER_TEXT.load(Ordering::Relaxed);
    let len = BROWSER_LEN.load(Ordering::Relaxed);
    PLATFORMS
        .iter()
        .map(|&(_, browser, _)| browser)
        .find(|browser| browser.as_ptr() as usize == text && browser.len() == len)
}

/// Writes `browser`, or Phoenix's own, into the inlined browser's code:
/// its first and last eight bytes, the last's offset, and the length.
fn write_browser(image: &Image, inline: &Inline, browser: Option<&str>) {
    let text = browser.map_or(BROWSER, str::as_bytes);
    let tail_at = text.len() - 8;
    let length = text.len() as u32;
    // A shorter length is written first and a longer one last, so a build
    // between the writes never counts bytes it did not write.
    let shrinks = image.read_u32(inline.length).is_some_and(|old| length < old);
    // SAFETY: each write is an immediate or displacement of an instruction
    // in the client properties' builder, which runs when Phoenix connects;
    // any mix of old and new values writes within the 16-byte allocation.
    let result = unsafe {
        let write_length = || image.patch(inline.length, &length.to_le_bytes());
        (if shrinks { write_length() } else { Ok(()) })
            .and_then(|()| image.patch(inline.tail, &text[tail_at..]))
            .and_then(|()| image.patch(inline.tail_at, &[tail_at as u8]))
            .and_then(|()| image.patch(inline.head, &text[..8]))
            .and_then(|()| if shrinks { Ok(()) } else { write_length() })
    };
    if let Err(error) = result {
        crate::log("client", "WARN", &format!("platform could not change the browser property: {error}"));
    }
}

/// Every platform's browser fits the inlined browser's room and its two
/// eight-byte writes.
const _: () = {
    let mut index = 0;
    while index < PLATFORMS.len() {
        let length = PLATFORMS[index].1.len();
        assert!(length >= 8 && length <= BROWSER_ROOM as usize);
        index += 1;
    }
};

extern "C" fn told_platform() {
    let _ = std::panic::catch_unwind(|| {
        let browser = chosen_browser().unwrap_or("another platform");
        crate::log("client", "INFO", &format!("told Discord's servers this is {browser}"));
    });
}

fn accepts(value: &str) -> bool {
    PLATFORMS.iter().any(|&(name, _, _)| name == value)
}

fn apply(value: Option<&str>) {
    let platform = value.and_then(|value| PLATFORMS.iter().find(|&&(name, _, _)| name == value));
    ON.store(0, Ordering::Relaxed);
    if let Some(&(_, browser, os)) = platform {
        BROWSER_TEXT.store(browser.as_ptr() as usize, Ordering::Relaxed);
        BROWSER_LEN.store(browser.len(), Ordering::Relaxed);
        OS_TEXT.store(os.as_ptr() as usize, Ordering::Relaxed);
        OS_LEN.store(os.len(), Ordering::Relaxed);
        ON.store(1, Ordering::Release);
    }
    let inline = *INLINE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(inline) = inline {
        match protoncord_hook::Image::main_module() {
            Ok(image) => write_browser(&image, &inline, platform.map(|&(_, browser, _)| browser)),
            Err(error) => crate::log("client", "WARN", &format!("platform could not change the browser property: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::accepts;

    #[test]
    fn takes_the_platforms_by_name() {
        for name in ["web", "android", "ios", "xbox", "playstation", "vr"] {
            assert!(accepts(name), "{name}");
        }
        assert!(!accepts("desktop"));
        assert!(!accepts(""));
    }

    /// Runs the locator and check, offline, on the installed Phoenix and on
    /// the Windows x64 builds kept for offline checks. Skips what is not on
    /// this PC.
    #[test]
    fn finds_the_client_properties_on_every_windows_build() {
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
