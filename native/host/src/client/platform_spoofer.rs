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

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const BROWSER: &[u8] = b"Discord Client";
/// How far after loading the text the call that copies it may be.
const CALL_WITHIN: usize = 0x20;
/// How far before the browser's copy the os property's may be.
const OS_BEFORE: usize = 0x40;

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

fn find(image: &Image) -> Vec<Site> {
    match browser_copies(image)[..] {
        [(browser, from)] => match os_copy(image, browser, from) {
            Some(os) => vec![Ok(from), Ok(browser + 5), Ok(os + 5)],
            None => {
                let why = "the os property is not copied just before the browser property".to_owned();
                vec![Err(why.clone()), Err(why.clone()), Err(why)]
            }
        },
        ref found => {
            let why = format!("found {} copies of the browser property, not 1", found.len());
            vec![Err(why.clone()), Err(why.clone()), Err(why)]
        }
    }
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for &after in &sites[1..] {
        if image.call_target(after - 5) != Some(sites[0]) {
            return Err("the client properties are no longer copied there".into());
        }
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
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

extern "C" fn told_platform() {
    let _ = std::panic::catch_unwind(|| {
        let text = BROWSER_TEXT.load(Ordering::Relaxed);
        let len = BROWSER_LEN.load(Ordering::Relaxed);
        let browser = PLATFORMS
            .iter()
            .map(|&(_, browser, _)| browser)
            .find(|browser| browser.as_ptr() as usize == text && browser.len() == len)
            .unwrap_or("another platform");
        crate::log("client", "INFO", &format!("told Discord's servers this is {browser}"));
    });
}

fn accepts(value: &str) -> bool {
    PLATFORMS.iter().any(|&(name, _, _)| name == value)
}

fn apply(value: Option<&str>) {
    let Some(&(_, browser, os)) = value.and_then(|value| PLATFORMS.iter().find(|&&(name, _, _)| name == value)) else {
        ON.store(0, Ordering::Relaxed);
        return;
    };
    ON.store(0, Ordering::Relaxed);
    BROWSER_TEXT.store(browser.as_ptr() as usize, Ordering::Relaxed);
    BROWSER_LEN.store(browser.len(), Ordering::Relaxed);
    OS_TEXT.store(os.as_ptr() as usize, Ordering::Relaxed);
    OS_LEN.store(os.len(), Ordering::Relaxed);
    ON.store(1, Ordering::Release);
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
}
