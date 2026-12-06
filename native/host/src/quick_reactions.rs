//! How many quick reactions a message's hover bar offers.
//!
//! The bar draws every quick reaction its props hold (see `hover_bar.rs`).
//! The chat list makes them once for all its rows through
//! `fn(out, &state, ...)` (2208 `0xcd4205c`, 2498 `0xbe28d6`): the
//! account's frequently used reactions, then, when there are fewer than
//! three, the defaults `100`, `laughing` and `sparkling_heart`, all cut by
//! `take(3)`. The take's count is an immediate,
//! `mov qword ptr [rdx + 0x20], 3`, just before the collect. The tweak
//! writes another count there; the list made after that has as many as
//! the account's frequently used reactions allow. 2208 makes the list on
//! every render; 2498 makes it as a conversation opens, so there a new
//! count shows in the next conversation opened.
//!
//! Anchors: the defaults are a table of three `&str`s in read-only data;
//! of the functions loading it, the one that stores the count 3 as a
//! 64-bit immediate once and compares a length with 3.

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Register};
use protoncord_hook::Image;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicUsize, Ordering},
};

/// Phoenix's own count.
const DEFAULT: u8 = 3;
/// The most a plugin may ask for.
const MOST: u8 = 20;
/// The defaults' names, in the table's order.
const DEFAULTS: [&[u8]; 3] = [b"100", b"laughing", b"sparkling_heart"];

pub(crate) const TWEAK: Tweak = Tweak { title: "Quick reactions", sites: &["quick_reactions_count"], find, check, install };

pub(crate) const MORE_CLIENT: crate::client::ClientTweak = crate::client::ClientTweak {
    name: protoncord_phoenix_api::TWEAK_MORE_QUICK_REACTIONS,
    feature: "client.more-quick-reactions",
    permission: "discord:interface",
    tweak: &TWEAK,
    accepts,
    apply,
};

/// Where the count's low byte is, once installed.
static SITE: AtomicUsize = AtomicUsize::new(0);
/// Serializes writes to it.
static WRITING: Mutex<()> = Mutex::new(());

/// The table of the three defaults' names.
fn defaults_table(image: &Image) -> Result<usize, String> {
    let last = DEFAULTS[2];
    let needles: Vec<Vec<u8>> = image
        .find_data(last)
        .into_iter()
        .map(|name| [name.to_le_bytes(), (last.len() as u64).to_le_bytes()].concat())
        .collect();
    let needles: Vec<&[u8]> = needles.iter().map(Vec::as_slice).collect();
    let mut tables: Vec<usize> = image
        .find_data_all(&needles)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.checked_sub(32))
        .filter(|&table| {
            DEFAULTS.iter().enumerate().all(|(k, name)| {
                let entry = table + 16 * k;
                image.read_usize(entry + 8) == Some(name.len())
                    && image.read_usize(entry).and_then(|text| image.read(text, name.len())) == Some(*name)
            })
        })
        .collect();
    tables.sort_unstable();
    tables.dedup();
    match tables[..] {
        [table] => Ok(table),
        _ => Err(format!("found {} tables of the default quick reactions, not 1", tables.len())),
    }
}

/// Where the count's immediate starts, if `function` cuts to three as
/// described above.
fn count_in(image: &Image, function: usize) -> Option<usize> {
    let body = code::function(image, function)?;
    let compares = body.iter().any(|instruction| {
        matches!(instruction.code(), Code::Cmp_rm64_imm8 | Code::Cmp_rm64_imm32)
            && instruction.op0_register() != Register::None
            && instruction.immediate(1) == u64::from(DEFAULT)
    });
    let stores: Vec<usize> = body
        .iter()
        .filter(|instruction| {
            instruction.code() == Code::Mov_rm64_imm32
                && instruction.memory_base() != Register::None
                && instruction.memory_index() == Register::None
                && instruction.immediate(1) == u64::from(DEFAULT)
        })
        .map(|instruction| instruction.next_ip() as usize - 4)
        .collect();
    match stores[..] {
        [count] if compares => Some(count),
        _ => None,
    }
}

fn find(image: &Image) -> Vec<Site> {
    let site = defaults_table(image).and_then(|table| {
        let mut users: Vec<usize> = image
            .lea_references(&[table])
            .into_iter()
            .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
            .collect();
        users.sort_unstable();
        users.dedup();
        let counts: Vec<usize> = users.into_iter().filter_map(|function| count_in(image, function)).collect();
        match counts[..] {
            [count] => Ok(count),
            _ => Err(format!("found {} cuts of the quick reactions, not 1", counts.len())),
        }
    });
    vec![site]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let (function, _) = image.function(sites[0]).ok_or("the quick reactions' cut is not in a function")?;
    if count_in(image, function) != Some(sites[0]) {
        return Err("the quick reactions' cut changed".into());
    }
    Ok(())
}

unsafe fn install(_: &Image, sites: &[usize]) -> Result<(), String> {
    SITE.store(sites[0], Ordering::Release);
    Ok(())
}

fn count(value: &str) -> Option<u8> {
    value.parse::<u8>().ok().filter(|count| (1..=MOST).contains(count))
}

fn accepts(value: &str) -> bool {
    count(value).is_some()
}

fn apply(value: Option<&str>) {
    let site = SITE.load(Ordering::Acquire);
    if site == 0 {
        return;
    }
    let count = value.and_then(count).unwrap_or(DEFAULT);
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let result = Image::main_module().and_then(|image| {
        // SAFETY: the low byte of the take's count, a 32-bit immediate whose
        // other bytes stay 0; a one-byte write is never seen half done, and
        // every count from 1 to `MOST` is a valid take.
        unsafe { image.patch(site, &[count]) }
    });
    match result {
        Err(error) => crate::log("hover-bar", "WARN", &format!("the quick reactions' count could not be changed: {error}")),
        Ok(()) => crate::log("hover-bar", "INFO", &format!("the hover bar offers up to {count} quick reactions")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_a_count_from_one_to_twenty() {
        assert_eq!(count("1"), Some(1));
        assert_eq!(count("8"), Some(8));
        assert_eq!(count("20"), Some(20));
        for bad in ["0", "21", "-1", "", "five", "3.5"] {
            assert!(!accepts(bad), "{bad}");
        }
    }

    /// Finds the cut in the installed Phoenix and in every kept build.
    #[test]
    fn finds_the_quick_reactions_cut_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            std::env::var_os("LOCALAPPDATA")
                .map(|local| std::path::PathBuf::from(local).join(r"DiscordPhoenix\app\Discord.exe"))
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let sites: Vec<usize> = find(&image).into_iter().collect::<Result<_, _>>().unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &sites).unwrap_or_else(|error| panic!("{target}: {error}"));
            assert_eq!(image.read(sites[0], 4), Some(&[DEFAULT, 0, 0, 0][..]), "{target}");
            eprintln!("{target}: quick reactions cut at {:x}", sites[0] - image.base());
        }
    }
}
