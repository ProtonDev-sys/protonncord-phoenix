//! No character limit in a protected conversation. What is written there
//! leaves as an envelope, or as an encrypted file when the envelope has no
//! room for it (`send::seal_message`), so Discord's 2,000 characters, or
//! 4,000 with Nitro, bound nothing the user writes: its upload size does.
//!
//! Phoenix asks one function for the account's limit, `fn(state) -> usize`,
//! wherever it counts: before it sends a message or an edit, to paint what
//! is past the limit in red, and to tell a screen reader that it is
//! reached. While the conversation on screen is protected it is answered
//! [`UNLIMITED`]. Three more functions decide whether a text's count is
//! shown, `fn(out, text, len, limit) -> out`, and show it past 2,000
//! characters whatever the limit; given [`UNLIMITED`] they are answered for:
//! no count.
//!
//! A paste of more than 4,000 characters becomes a `message.txt`. One
//! function says whether it does, `fn(text, len) -> bool`, which is a call
//! of the function that counts characters and a comparison. In a protected
//! conversation that call is answered 0, and the paste stays text.
//!
//! Anchor: the length check (`client/long_messages.rs`) calls the limit and
//! then the count of characters, and nothing else, in every build; the rest
//! is found by its calls of the latter.

use crate::{client, code, policy, sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::sync::OnceLock;

/// The limit in a protected conversation. Phoenix subtracts from it and
/// adds to it, so it is not the largest number there is.
const UNLIMITED: usize = 1 << 30;
/// The longest paste that stays text. The message box reads and lays out
/// all of its text again at every key; a longer paste is a file as it is
/// anywhere else, and is encrypted as one.
const LONGEST_PASTE: usize = 100_000;

/// `sub rsp, 0x28; call count; cmp rax, 4001; setae al; add rsp, 0x28; ret`,
/// all there is of the question whether a paste becomes a file.
const PASTE_TO_FILE: Pattern = Pattern::new("48 83 EC 28 E8 ?? ?? ?? ?? 48 3D A1 0F 00 00 0F 93 C0 48 83 C4 28 C3");
/// Where it calls the count.
const PASTE_COUNTS: usize = 4;

/// `cmp r64, 0x7d1`: a count is shown past 2,000 characters.
const PAST_SHORT: Pattern = Pattern::new("?? 81 ?? D1 07 00 00");
/// `mov qword ptr [r64], 2`: there is no count to show.
const WRITES_NONE: Pattern = Pattern::new("48 C7 ?? 02 00 00 00");
const NO_COUNT: usize = 2;
/// The functions that decide on a count are short.
const MOST: usize = 0x100;
/// The message box's, its editor's and that of the other boxes.
const COUNTS: usize = 3;

pub(crate) const LIMIT: Tweak = Tweak {
    title: "Encrypted message length",
    sites: &["encrypted_length_check", "encrypted_length_limit", "encrypted_paste_to_file"],
    find: find_limit,
    check: check_limit,
    install: install_limit,
};

pub(crate) const COUNT: Tweak = Tweak {
    title: "Encrypted message count",
    sites: &["encrypted_count_check", "encrypted_count_1", "encrypted_count_2", "encrypted_count_3"],
    find: find_counts,
    check: check_counts,
    install: install_counts,
};

pub(crate) const PATTERNS: [Pattern; 2] = [client::LENGTH_LIMIT_TEST, PASTE_TO_FILE];

/// What the length check at `check` calls: the account's limit, and the
/// count of a text's characters.
fn asked(image: &Image, check: usize) -> Result<(usize, usize), String> {
    match code::call_targets(image, check).as_deref() {
        Some(&[limit, count]) if limit != count => Ok((limit, count)),
        _ => Err("the message length check changed".into()),
    }
}

fn starts(image: &Image, function: usize) -> bool {
    image.function(function).is_some_and(|(start, _)| start == function)
}

fn is_paste(image: &Image, function: usize, count: usize) -> bool {
    starts(image, function)
        && image.read(function, PASTE_TO_FILE.span()).is_some_and(|bytes| PASTE_TO_FILE.matches(bytes))
        && image.call_target(function + PASTE_COUNTS) == Some(count)
}

/// Whether the function at `function` decides on a text's count.
fn decides_count(image: &Image, function: usize, count: usize) -> bool {
    image.function(function).is_some_and(|(start, end)| start == function && end - start <= MOST)
        && image
            .function_code(function)
            .is_some_and(|code| !PAST_SHORT.find_in(code).is_empty() && !WRITES_NONE.find_in(code).is_empty())
        && code::call_targets(image, function).is_some_and(|targets| targets.first() == Some(&count))
}

fn one(mut found: Vec<usize>, what: &str) -> Site {
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        _ => Err(format!("found {} {what}, not 1", found.len())),
    }
}

fn find_limit(image: &Image) -> Vec<Site> {
    let check = client::length_check(image);
    let asked = check.clone().and_then(|check| asked(image, check));
    let paste = asked.clone().and_then(|(_, count)| {
        let found = image.scan(PASTE_TO_FILE).into_iter().filter(|&function| is_paste(image, function, count));
        one(found.collect(), "functions that make a paste a file")
    });
    vec![check, asked.map(|(limit, _)| limit), paste]
}

fn check_limit(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[check, limit, paste] = sites else { return Err("three sites are needed".into()) };
    let (asked, count) = asked(image, check)?;
    if asked != limit || !starts(image, limit) {
        return Err("the account's message length changed".into());
    }
    if !is_paste(image, paste, count) {
        return Err("what makes a paste a file changed".into());
    }
    Ok(())
}

fn find_counts(image: &Image) -> Vec<Site> {
    let check = client::length_check(image);
    let counts = check.clone().and_then(|check| {
        let (_, count) = asked(image, check)?;
        let mut found: Vec<usize> = image
            .call_references(&[count])
            .into_iter()
            .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
            .filter(|&function| decides_count(image, function, count))
            .collect();
        found.sort_unstable();
        found.dedup();
        if found.len() != COUNTS {
            return Err(format!("found {} functions that decide on a count, not {COUNTS}", found.len()));
        }
        Ok(found)
    });
    let sites = (0..COUNTS).map(|index| counts.clone().map(|found| found[index]));
    std::iter::once(check).chain(sites).collect()
}

fn check_counts(image: &Image, sites: &[usize]) -> Result<(), String> {
    let (&check, counts) = sites.split_first().ok_or("four sites are needed")?;
    let (_, count) = asked(image, check)?;
    if counts.len() != COUNTS || !counts.iter().all(|&function| decides_count(image, function, count)) {
        return Err("what decides on a text's count changed".into());
    }
    Ok(())
}

/// Whether the conversation on screen is protected: the one whose message
/// box is being drawn, else the one the chat pane shows. A wrong answer is
/// harmless. Discord refuses a message over its limit, and nothing here
/// decides what leaves as it was typed.
fn protected() -> bool {
    #[cfg(test)]
    if let Some(protected) = tests::PROTECTED.with(std::cell::Cell::get) {
        return protected;
    }
    let on_screen =
        crate::composer::drawing().or_else(crate::chat::shown).or_else(|| crate::navigation::current().ok());
    on_screen.and_then(policy::try_channel_protected).unwrap_or(false)
}

type Limit = unsafe extern "C" fn(usize) -> usize;
type Characters = unsafe extern "C" fn(usize, usize) -> usize;
type Count = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;

static LIMIT_ORIGINAL: OnceLock<Limit> = OnceLock::new();
static CHARACTERS: OnceLock<Characters> = OnceLock::new();
static COUNT_ORIGINALS: [OnceLock<Count>; COUNTS] = [const { OnceLock::new() }; COUNTS];

unsafe fn install_limit(image: &Image, sites: &[usize]) -> Result<(), String> {
    let &[_, limit, paste] = sites else { return Err("three sites are needed".into()) };
    // SAFETY: the caller guarantees no thread runs the functions; the
    // detours have their signatures.
    unsafe {
        let original = protoncord_hook::hook::hook_near(image, limit, protoncord_hook::detour!(message_limit, 1))?;
        let _ = LIMIT_ORIGINAL.set(std::mem::transmute::<usize, Limit>(original));
        let count = protoncord_hook::hook::redirect_call(image, paste + PASTE_COUNTS, pasted_characters as *const () as usize)?;
        let _ = CHARACTERS.set(std::mem::transmute::<usize, Characters>(count));
    }
    Ok(())
}

unsafe fn install_counts(image: &Image, sites: &[usize]) -> Result<(), String> {
    let detours = [
        protoncord_hook::detour!(count_shown::<0>, 4),
        protoncord_hook::detour!(count_shown::<1>, 4),
        protoncord_hook::detour!(count_shown::<2>, 4),
    ];
    for ((&function, detour), original) in sites[1..].iter().zip(detours).zip(&COUNT_ORIGINALS) {
        // SAFETY: as for the limit.
        unsafe {
            let hooked = protoncord_hook::hook(image, function, detour)?;
            let _ = original.set(std::mem::transmute::<usize, Count>(hooked));
        }
    }
    Ok(())
}

unsafe extern "C" fn message_limit(state: usize) -> usize {
    if std::panic::catch_unwind(protected).unwrap_or(false) {
        return UNLIMITED;
    }
    let original = LIMIT_ORIGINAL.get().expect("installed before use");
    // SAFETY: forwards Phoenix's own argument.
    unsafe { original(state) }
}

/// How many characters a pasted text has, for the question whether it
/// becomes a file.
unsafe extern "C" fn pasted_characters(text: usize, len: usize) -> usize {
    let original = CHARACTERS.get().expect("installed before use");
    // SAFETY: forwards Phoenix's own arguments.
    let characters = unsafe { original(text, len) };
    if characters <= LONGEST_PASTE && std::panic::catch_unwind(protected).unwrap_or(false) { 0 } else { characters }
}

unsafe extern "C" fn count_shown<const INDEX: usize>(out: usize, text: usize, len: usize, limit: usize) -> usize {
    if limit == UNLIMITED {
        // SAFETY: `out` is the answer, whose first word says there is no
        // count; nothing else of it is then read.
        unsafe { *(out as *mut usize) = NO_COUNT };
        return out;
    }
    let original = COUNT_ORIGINALS[INDEX].get().expect("installed before use");
    // SAFETY: forwards Phoenix's own arguments.
    unsafe { original(out, text, len, limit) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// Whether the conversation on screen is protected, for a test.
        pub(super) static PROTECTED: Cell<Option<bool>> = const { Cell::new(None) };
    }

    /// The first Phoenix whose counts are decided as [`decides_count`] says.
    const COUNTS_SINCE: [u64; 3] = [2, 0, 101652];

    /// Whether the build at `path` is an older one, which goes on showing
    /// its count: the Discord Development that Phoenix was before it became
    /// part of Discord, or a version before [`COUNTS_SINCE`].
    pub(crate) fn counts_otherwise(path: &std::path::Path) -> bool {
        version(path).map_or_else(|| path.ends_with("DiscordDevelopment.exe"), |version| version < COUNTS_SINCE)
    }

    /// The version in a build's path, such as `.../phoenix-2.0.101989/`.
    pub(crate) fn version(path: &std::path::Path) -> Option<[u64; 3]> {
        path.ancestors().find_map(|folder| {
            let name = folder.file_name()?.to_str()?;
            let name = name.trim_start_matches("phoenix-").split('-').next()?;
            let parts: Vec<u64> = name.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
            parts.get(..3)?.try_into().ok()
        })
    }

    fn sites(image: &Image, tweak: &Tweak) -> Result<Vec<usize>, String> {
        let sites: Vec<usize> = (tweak.find)(image).into_iter().collect::<Result<_, _>>()?;
        (tweak.check)(image, &sites)?;
        Ok(sites)
    }

    #[test]
    fn finds_the_limit_and_its_counts_on_every_windows_build() {
        for path in crate::windows_builds() {
            let image = Image::open(&path, None).unwrap();
            let name = path.display();
            let found = sites(&image, &LIMIT).unwrap_or_else(|error| panic!("{name}: {error}"));
            let [_, limit, paste] = found[..] else { unreachable!() };
            eprintln!("{name}: limit {:x}, paste {:x}", limit - image.base(), paste - image.base());
            match sites(&image, &COUNT) {
                Ok(found) => {
                    let found: Vec<String> = found[1..].iter().map(|site| format!("{:x}", site - image.base())).collect();
                    eprintln!("{name}: counts {}", found.join(", "));
                }
                Err(error) => assert!(counts_otherwise(&path), "{name}: {error}"),
            }
        }
    }

    /// Phoenix's own functions, run from its image once they are hooked.
    #[test]
    #[ignore = "changes the mapped Phoenix other tests read; run it alone with --ignored"]
    fn phoenix_counts_nothing_in_a_protected_conversation() {
        let newest = crate::windows_builds().into_iter().filter(|path| version(path) >= Some(COUNTS_SINCE)).max();
        let Some(path) = newest else { return eprintln!("no Phoenix to run here") };
        let image = Image::map(&path).unwrap();
        let (limit, counts) = (sites(&image, &LIMIT).unwrap(), sites(&image, &COUNT).unwrap());
        let text = "x".repeat(LONGEST_PASTE + 1);
        let at = text.as_ptr() as usize;
        // SAFETY: nothing runs in the mapped image but what is called here:
        // functions that read a text, and write an answer no longer than
        // `answer`. The length check asks for the account's limit, which is
        // answered before its state, here null, is looked at.
        unsafe {
            install_limit(&image, &limit).unwrap();
            install_counts(&image, &counts).unwrap();
            let check: Count = std::mem::transmute::<usize, Count>(limit[0]);
            let becomes_file: unsafe extern "C" fn(usize, usize) -> bool = std::mem::transmute(limit[2]);
            let shows = |function: usize, len: usize, limit: usize| {
                let mut answer = [0usize; 16];
                std::mem::transmute::<usize, Count>(function)(&raw mut answer as usize, at, len, limit);
                answer[0] != NO_COUNT
            };
            PROTECTED.set(Some(false));
            assert!(!becomes_file(at, 4000));
            assert!(becomes_file(at, 4001));
            for &count in &counts[1..] {
                assert!(!shows(count, 100, 2000));
                assert!(shows(count, 1990, 2000));
                assert!(shows(count, 2100, 2000));
            }
            PROTECTED.set(Some(true));
            assert!(!becomes_file(at, 4001));
            assert!(!becomes_file(at, LONGEST_PASTE));
            assert!(becomes_file(at, LONGEST_PASTE + 1));
            assert_eq!(message_limit(0), UNLIMITED);
            for &count in &counts[1..] {
                assert!(!shows(count, 100, message_limit(0)));
                assert!(!shows(count, 50_000, message_limit(0)));
            }
            let mut answer = [0u8; 0x40];
            check(&raw mut answer as usize, 0, at, 50_000);
            assert_eq!(answer[0x10], 2, "it fits");
        }
        PROTECTED.set(None);
    }
}
