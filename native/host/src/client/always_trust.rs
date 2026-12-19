//! `always-trust`: links open without the "Leaving Discord" dialog, as
//! Vencord's AlwaysTrust does.
//!
//! Before opening a masked link, Phoenix asks whether its domain (or, for a
//! link to an application, its protocol) is trusted. Each question is a
//! function `fn(ops, &str, ..) -> bool` that reads the trusted lists kept in
//! local storage under `libdiscord.masked_link.trusted`; the dialog's
//! "Trust ... links from now on" first asks the same question, then adds to
//! the list. The tweak finds both questions through that key (see
//! [`questions`]). While a plugin asks, both answer yes. The trusted lists
//! are never changed.
//!
//! Since 2.0.101989 the domain question takes a fourth argument, a function
//! it calls through Control Flow Guard. A detour that passed on three left
//! whatever was in R9 there, and opening a link ended Discord with a CFG
//! fail-fast. The detours pass on four, and [`protoncord_hook::detour!`]
//! refuses the hook if a later build reads more.

use super::ClientTweak;
use crate::{sites::Site, tweaks::Tweak};
use protoncord_hook::Image;
use std::{
    collections::BTreeSet,
    ffi::c_void,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// The local storage key of the trusted domains and protocols.
const KEY: &[u8] = b"libdiscord.masked_link.trusted";

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Always trust links",
    sites: &["trusted_domain", "trusted_protocol"],
    find,
    check,
    install,
};

pub(super) const CLIENT: ClientTweak = ClientTweak {
    name: protoncord_phoenix_api::TWEAK_ALWAYS_TRUST,
    feature: "client.always-trust",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts: super::no_value,
    apply,
};

static ON: AtomicBool = AtomicBool::new(false);
static ORIGINALS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

type Question = unsafe extern "C" fn(*const c_void, *const u8, usize, usize) -> bool;

/// The `&'static str`s (pointer and length) that name the key.
fn key_strings(image: &Image) -> Vec<usize> {
    let names: Vec<[u8; 8]> = image.find_data(KEY).into_iter().map(usize::to_le_bytes).collect();
    let needles: Vec<&[u8]> = names.iter().map(|bytes| &bytes[..]).collect();
    image
        .find_data_all(&needles)
        .into_iter()
        .flatten()
        .filter(|&at| image.read_usize(at + 8) == Some(KEY.len()))
        .collect()
}

/// The functions that contain a call to one of `targets`.
fn callers(image: &Image, targets: &[usize]) -> BTreeSet<usize> {
    image.call_references(targets).into_iter().filter_map(|(_, site)| image.function(site)).map(|(start, _)| start).collect()
}

fn find(image: &Image) -> Vec<Site> {
    let found = questions(image);
    match found[..] {
        [domain, protocol] => vec![Ok(domain), Ok(protocol)],
        _ => {
            let why = format!("found {} trusted link questions, not 2", found.len());
            vec![Err(why.clone()), Err(why)]
        }
    }
}

/// The two questions: the functions that call one loading the key (the
/// reader, and in some builds the writers too), less those that call
/// another of them (the "trust from now on" functions, which ask first).
/// One function, deciding whether to ask before opening a link, calls
/// both; 2.0.101321 reads the key elsewhere too, so the two are the pair
/// one function asks. The larger, which first compares with Discord's own
/// host, asks about domains.
fn questions(image: &Image) -> Vec<usize> {
    let strings = key_strings(image);
    let users: Vec<usize> = image
        .lea_references(&strings)
        .into_iter()
        .filter_map(|(_, site)| image.function(site))
        .map(|(start, _)| start)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let around = callers(image, &users);
    let mut found: Vec<(usize, usize)> = around
        .iter()
        .copied()
        .filter(|&candidate| calls_in(image, candidate).iter().all(|callee| *callee == candidate || !around.contains(callee)))
        .filter_map(|start| image.function(start).map(|(start, end)| (end - start, start)))
        .collect();
    found.sort_unstable_by(|a, b| b.cmp(a));
    let found: Vec<usize> = found.into_iter().map(|(_, start)| start).collect();
    let mut pairs = Vec::new();
    for (index, &domain) in found.iter().enumerate() {
        for &protocol in &found[index + 1..] {
            let asks_both = callers(image, &[domain]).into_iter().any(|caller| calls_in(image, caller).contains(&protocol));
            if asks_both {
                pairs.push([domain, protocol]);
            }
        }
    }
    match pairs[..] {
        [pair] => pair.to_vec(),
        // What there is, for the count in the error.
        _ if pairs.is_empty() && found.len() != 2 => found,
        _ => pairs.into_iter().flatten().collect(),
    }
}

/// The targets of the direct calls in the function at `start`.
fn calls_in(image: &Image, start: usize) -> BTreeSet<usize> {
    let Some(code) = image.function_code(start) else {
        return BTreeSet::new();
    };
    code.windows(5)
        .enumerate()
        .filter(|(_, bytes)| bytes[0] == 0xe8)
        .filter_map(|(at, _)| image.call_target(start + at))
        .filter(|&target| image.function(target).is_some_and(|(begin, _)| begin == target))
        .collect()
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    for &site in sites {
        if image.function(site).map(|(start, _)| start) != Some(site) {
            return Err("a trusted link question is not a function".into());
        }
        if !reads_the_key(image, site) {
            return Err("a trusted link question no longer reads the trusted lists".into());
        }
    }
    Ok(())
}

/// Whether the function at `start` calls one that loads the key.
fn reads_the_key(image: &Image, start: usize) -> bool {
    calls_in(image, start).into_iter().any(|target| {
        let Some(callee) = image.function_code(target) else {
            return false;
        };
        callee.windows(7).enumerate().any(|(at, bytes)| {
            matches!(bytes[0], 0x48 | 0x4c)
                && bytes[1] == 0x8d
                && bytes[2] & 0xc7 == 0x05
                && (target + at + 7)
                    .checked_add_signed(i32::from_le_bytes(bytes[3..7].try_into().unwrap()) as isize)
                    .is_some_and(|string| {
                        image.read_usize(string + 8) == Some(KEY.len())
                            && image.read_usize(string).and_then(|text| image.read(text, KEY.len())) == Some(KEY)
                    })
        })
    })
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let entries = [protoncord_hook::detour!(domain_entry, 4), protoncord_hook::detour!(protocol_entry, 4)];
    for (index, (&site, entry)) in sites.iter().zip(entries).enumerate() {
        // SAFETY: the caller guarantees no thread runs the question; the
        // detour passes on all four argument registers, and the hook is
        // refused if the question reads more.
        let original = unsafe { protoncord_hook::hook(image, site, entry)? };
        ORIGINALS[index].store(original, Ordering::Release);
    }
    Ok(())
}

unsafe extern "C" fn domain_entry(ops: *const c_void, text: *const u8, len: usize, fourth: usize) -> bool {
    unsafe { answer(0, ops, text, len, fourth) }
}

unsafe extern "C" fn protocol_entry(ops: *const c_void, text: *const u8, len: usize, fourth: usize) -> bool {
    unsafe { answer(1, ops, text, len, fourth) }
}

/// Phoenix's answer, or yes while a plugin asks.
unsafe fn answer(index: usize, ops: *const c_void, text: *const u8, len: usize, fourth: usize) -> bool {
    // SAFETY: the trampoline is installed before the hook can be reached.
    let original: Question = unsafe { std::mem::transmute(ORIGINALS[index].load(Ordering::Acquire)) };
    // SAFETY: Phoenix's own arguments, all four passed on unchanged.
    let trusted = unsafe { original(ops, text, len, fourth) };
    if trusted || !ON.load(Ordering::Relaxed) {
        return trusted;
    }
    let _ = std::panic::catch_unwind(|| {
        let to = if index == 0 { "a website" } else { "an application" };
        crate::log("client", "INFO", &format!("trusted a link to {to} without asking"));
    });
    true
}

fn apply(value: Option<&str>) {
    ON.store(value.is_some(), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments the detours take and pass on: `ops`, the text, its
    /// length, and the domain question's fourth (the protocol question
    /// ignores it).
    const ARGUMENTS: usize = 4;

    /// Both questions are found on every Windows build, and neither reads
    /// more arguments than the detours pass on: 2.0.101989's domain
    /// question read a fourth, and three passed on ended Discord when a
    /// link was opened.
    #[test]
    fn finds_both_questions_and_passes_on_their_arguments() {
        let mut builds: Vec<_> = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").collect();
        for (version, path) in protoncord_hook::builds::windows_history() {
            if !builds.iter().any(|(_, other)| *other == path) {
                builds.push((format!("win-x64/{version}"), path));
            }
        }
        let installed = protoncord_hook::location::installed().filter(|path| path.is_file());
        let candidate = std::env::var_os("PROTONCORD_PHOENIX").map(std::path::PathBuf::from);
        for (name, path) in [("installed", installed), ("candidate", candidate)] {
            if let Some(path) = path {
                builds.push((name.to_owned(), path));
            }
        }
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            for (name, &site) in ["domain", "protocol"].iter().zip(&sites) {
                let takes = protoncord_hook::arguments::arguments(&image, site)
                    .unwrap_or_else(|| panic!("{target}: cannot read the arguments of the {name} question"));
                assert!(takes <= ARGUMENTS, "{target}: the {name} question takes {takes} arguments, its detour passes on {ARGUMENTS}");
                eprintln!("{target}: {name} question {:x} takes {takes}", site - image.base());
            }
        }
    }
}
