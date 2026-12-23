//! `long-messages`: a message over Discord's length limit is sent on to the
//! send hooks instead of being refused, for plugins that make it fit, as
//! Equicord's SplitLargeMessages does with its length bypass.
//!
//! Before Phoenix sends or edits a message it asks one small function
//! whether the text fits: `fn(out, state, text, len) -> out`. It counts the
//! text, asks the account's limit (2000, or 4000 with Nitro), and writes the
//! count and the limit with a tag at `out + 0x10`: 2 when it fits, 1 when
//! it is too long but within Nitro's limit, 0 when it is too long for
//! anyone. Anything but 2 opens "Your message is too long" and sends
//! nothing. While a plugin asks, the tweak writes 2 over the answer, so the
//! message goes on to the send hooks, which must make it fit: Discord
//! refuses a message over the limit.
//!
//! Anchor: the only `cmp r64, 0x7d1; setb cl` in Phoenix, in a function
//! that writes `mov cl, 2` before it.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

/// `cmp r64, 0x7d1; setb cl`: is the limit Nitro's or less.
pub(crate) const LIMIT_TEST: Pattern = Pattern::new("48 81 ?? D1 07 00 00 0F 92 C1");
/// `mov cl, 2`: the tag of a text that fits.
const FITS: [u8; 2] = [0xb1, 0x02];
/// `mov byte ptr [rsi + 0x10], cl`: the tag written.
const WRITES_TAG: [u8; 3] = [0x88, 0x4e, 0x10];
/// The function is short; anything longer is not it.
const MOST: usize = 0x80;
/// Where the answer keeps its tag, and the tag of a text that fits.
const TAG: usize = 0x10;
const FITS_TAG: u8 = 2;

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Long messages",
    sites: &["message_length_check"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_LONG_MESSAGES,
    feature: "client.long-messages",
    permission: "messages:rewrite",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

type Check = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;

static ON: AtomicBool = AtomicBool::new(false);
static ORIGINAL: OnceLock<Check> = OnceLock::new();

/// Whether the function at `start` is the length check: short, and
/// answering "fits" and writing the tag.
fn is_check(image: &Image, start: usize) -> bool {
    image.function(start).is_some_and(|(begin, end)| begin == start && end - start <= MOST)
        && image.function_code(start).is_some_and(|code| {
            code.windows(2).any(|bytes| bytes == FITS) && code.windows(3).any(|bytes| bytes == WRITES_TAG)
        })
}

/// The one length check.
pub(crate) fn length_check(image: &Image) -> Site {
    let mut found: Vec<usize> = image
        .scan(LIMIT_TEST)
        .into_iter()
        .filter_map(|site| image.function(site).map(|(start, _)| start))
        .filter(|&start| is_check(image, start))
        .collect();
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        _ => Err(format!("found {} message length checks, not 1", found.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    vec![length_check(image)]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    if !is_check(image, sites[0]) {
        return Err("the message length check changed".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the function; the detour
    // has its signature.
    unsafe {
        let original = protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(checked_length, 4))?;
        let _ = ORIGINAL.set(std::mem::transmute::<usize, Check>(original));
    }
    Ok(())
}

unsafe extern "C" fn checked_length(out: usize, state: usize, text: usize, len: usize) -> usize {
    let original = ORIGINAL.get().expect("installed before use");
    let _ = std::panic::catch_unwind(|| crate::send_wait::checked(text, len));
    // SAFETY: forwards Phoenix's own arguments.
    let result = unsafe { original(out, state, text, len) };
    if ON.load(Ordering::Acquire) {
        // SAFETY: the original wrote its answer at `out`, whose tag is a
        // byte at `TAG`.
        let tag = unsafe { ((out + TAG) as *mut u8).as_mut() };
        if let Some(tag) = tag
            && *tag != FITS_TAG
        {
            *tag = FITS_TAG;
            let _ = std::panic::catch_unwind(|| {
                crate::log("client", "INFO", "a message over the length limit goes on to the send hooks");
            });
        }
    }
    result
}

fn apply(value: Option<&str>) {
    ON.store(value.is_some(), Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_length_check_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            protoncord_hook::location::installed()
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: length check {:x}", sites[0] - image.base());
        }
    }
}
