//! Phoenix's own sounds, which plugins replace through `protoncord.audio`.
//!
//! Every sound Phoenix plays from its bundled files, a notification's,
//! a call's or a voice event's, a preview in Settings included, is loaded
//! by one function: `fn(out, name: &str) -> out`, which formats
//! `"{name}.mp3"`, asks the bundled files for it and writes an
//! `Option<Cow<'static, [u8]>>` of three words to `out`: `-2` in the first
//! for none, `-1` for a borrowed slice (pointer and length after it), or a
//! `Vec`'s capacity. The notification sound player (the function that logs
//! `notification sound: playing`) calls it first, with the request's sound
//! name. The hook answers a replaced name with a borrowed slice of the
//! plugin's file, so Phoenix decodes it as it would its own and never frees
//! it. Each file is kept for the rest of the run, as Phoenix may still be
//! playing it after a plugin changes it; the same file given again is kept
//! once. A name a plugin points at another of Phoenix's sounds is loaded
//! as that sound, by the loader itself.

use crate::{code, sites::Site, tweaks::Tweak};
use protoncord_hook::{Image, Pattern};
use std::{
    collections::{BTreeMap, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// What the notification sound player logs.
const PLAYING: &[u8] = b"notification sound: playing";
/// The file name's ending the loader formats.
const EXTENSION: &[u8] = b".mp3";
/// `mov qword ptr [rsi], -2`: the loader answering none.
const ANSWERS_NONE: Pattern = Pattern::new("48 C7 06 FE FF FF FF");
/// The borrowed slice in the answer's first word.
const BORROWED: usize = usize::MAX;
/// The most bytes of distinct files kept in one run.
const MOST_KEPT: usize = 64 << 20;

pub(crate) const TWEAK: Tweak = Tweak { title: "Sound files", sites: &["sound_file"], find, check, install };

/// Whether any sound is replaced.
static ANY: AtomicBool = AtomicBool::new(false);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// What Phoenix plays for a sound a plugin replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Replacement {
    /// A plugin's file.
    File(&'static [u8]),
    /// Another of Phoenix's own sounds, by name.
    Sound(&'static str),
}

/// Each plugin generation's replacements, by sound name.
static OWNED: RwLock<BTreeMap<u64, HashMap<String, Replacement>>> = RwLock::new(BTreeMap::new());
/// The names sounds were pointed at, each kept once for the run.
static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
/// The files ever given, by a hash of their bytes, and how many bytes they
/// hold in all.
static KEPT: Mutex<(Vec<(u64, &'static [u8])>, usize)> = Mutex::new((Vec::new(), 0));

/// Why a sound cannot be replaced.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Not a sound name, or not a sound file.
    Invalid,
    /// More files than a run keeps.
    Full,
}

/// The functions that load `at`.
fn loaders(image: &Image, at: &[usize]) -> Vec<usize> {
    let mut found: Vec<usize> =
        image.lea_references(at).into_iter().filter_map(|(_, site)| image.function(site)).map(|(start, _)| start).collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The sound loader: of the functions the notification sound player calls,
/// the one that loads the `.mp3` it formats the name with.
fn loader(image: &Image) -> Result<usize, String> {
    let player = match loaders(image, &image.find_data(PLAYING))[..] {
        [player] => player,
        ref found => return Err(format!("found {} notification sound players, not 1", found.len())),
    };
    let mut callees = code::call_targets(image, player).ok_or("the notification sound player is unreadable")?;
    callees.sort_unstable();
    callees.dedup();
    let formats = |function: usize| {
        code::function_loads(image, function).is_some_and(|loads| {
            loads.iter().any(|&(_, target)| image.read(target, 8).is_some_and(|bytes| bytes.windows(4).any(|w| w == EXTENSION)))
        })
    };
    match callees.into_iter().filter(|&callee| formats(callee)).collect::<Vec<_>>()[..] {
        [loader] => Ok(loader),
        ref found => Err(format!("found {} sound loaders, not 1", found.len())),
    }
}

fn find(image: &Image) -> Vec<Site> {
    vec![loader(image)]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let site = sites[0];
    if loader(image)? != site || image.function(site).map(|(start, _)| start) != Some(site) {
        return Err("the sound loader moved".into());
    }
    let code = image.function_code(site).ok_or("the sound loader is unreadable")?;
    if ANSWERS_NONE.find_in(code).is_empty() {
        return Err("the sound loader no longer answers none as it did".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    // SAFETY: the caller guarantees no thread runs the loader; `load` takes
    // and passes on its three arguments.
    let original = unsafe { protoncord_hook::hook(image, sites[0], protoncord_hook::Detour::of(load as unsafe extern "C-unwind" fn(_, _, _) -> _))? };
    ORIGINAL.store(original, Ordering::Release);
    Ok(())
}

/// The loader: `fn(out, name pointer, name length) -> out`. It may unwind.
type LoadFn = unsafe extern "C-unwind" fn(*mut [usize; 3], *const u8, usize) -> *mut [usize; 3];

unsafe extern "C-unwind" fn load(out: *mut [usize; 3], name: *const u8, length: usize) -> *mut [usize; 3] {
    if ANY.load(Ordering::Acquire) && !out.is_null() && !name.is_null() {
        // SAFETY: Phoenix lends the name for the call.
        let name = unsafe { std::slice::from_raw_parts(name, length) };
        let replaced = std::panic::catch_unwind(|| replacement(name)).ok().flatten();
        if let Some(Replacement::Sound(other)) = replaced {
            let _ = std::panic::catch_unwind(|| {
                let name = String::from_utf8_lossy(name);
                crate::log("sounds", "INFO", &format!("Phoenix plays its sound {other} for its sound {name}"));
            });
            // SAFETY: the original loader, given a name that lives for the
            // run in place of Phoenix's.
            return unsafe {
                let original: LoadFn = std::mem::transmute(ORIGINAL.load(Ordering::Acquire));
                original(out, other.as_ptr(), other.len())
            };
        }
        if let Some(Replacement::File(file)) = replaced {
            // SAFETY: `out` is where Phoenix wants the answer.
            unsafe { out.write([BORROWED, file.as_ptr() as usize, file.len()]) };
            let _ = std::panic::catch_unwind(|| {
                let name = String::from_utf8_lossy(name);
                crate::log("sounds", "INFO", &format!("Phoenix plays a plugin's file ({} bytes) for its sound {name}", file.len()));
            });
            return out;
        }
    }
    // SAFETY: the original loader, called as Phoenix called it.
    unsafe {
        let original: LoadFn = std::mem::transmute(ORIGINAL.load(Ordering::Acquire));
        original(out, name, length)
    }
}

/// What the newest plugin to replace `name` gave, if any did.
fn replacement(name: &[u8]) -> Option<Replacement> {
    let name = std::str::from_utf8(name).ok()?;
    let owned = OWNED.read().unwrap_or_else(PoisonError::into_inner);
    // The newest generation's wins: owners are numbered as they load.
    owned.values().rev().find_map(|sounds| sounds.get(name).copied())
}

/// The kept copy of `bytes`: the same file given again is kept once.
fn keep(bytes: &[u8]) -> Result<&'static [u8], Refused> {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let hash = hasher.finish();
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&(_, file)) = kept.0.iter().find(|&&(other, file)| other == hash && file == bytes) {
        return Ok(file);
    }
    if kept.1 + bytes.len() > MOST_KEPT {
        return Err(Refused::Full);
    }
    // Phoenix may hold it for as long as it runs.
    let file: &'static [u8] = Box::leak(bytes.to_vec().into_boxed_slice());
    kept.0.push((hash, file));
    kept.1 += bytes.len();
    Ok(file)
}

/// Has Phoenix play `bytes` for its sound `name`, for one plugin
/// generation; empty `bytes` give the sound back.
pub(crate) fn set(owner: u64, name: &str, bytes: &[u8]) -> Result<(), Refused> {
    if !protoncord_phoenix_api::is_sound_name(name) {
        return Err(Refused::Invalid);
    }
    let file = if bytes.is_empty() {
        None
    } else {
        let kind = protoncord_phoenix_api::sound_kind(bytes).ok_or(Refused::Invalid)?;
        if bytes.len() > protoncord_phoenix_api::MAX_SOUND_BYTES {
            return Err(Refused::Invalid);
        }
        Some((kind, keep(bytes)?))
    };
    put(owner, name, file.map(|(_, file)| Replacement::File(file)));
    let what = match file {
        Some((kind, file)) => format!("a plugin replaced the sound {name} with a {kind} file of {} bytes", file.len()),
        None => format!("the sound {name} is Phoenix's again"),
    };
    crate::log("sounds", "INFO", &what);
    Ok(())
}

/// Has Phoenix play its own sound `other` for its sound `name`, for one
/// plugin generation; an empty `other` gives the sound back.
pub(crate) fn alias(owner: u64, name: &str, other: &str) -> Result<(), Refused> {
    if !protoncord_phoenix_api::is_sound_name(name) || !(other.is_empty() || protoncord_phoenix_api::is_sound_name(other)) || name == other {
        return Err(Refused::Invalid);
    }
    let other = (!other.is_empty()).then(|| {
        let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
        match names.iter().find(|kept| **kept == other) {
            Some(kept) => *kept,
            None => {
                let kept: &'static str = Box::leak(other.to_owned().into_boxed_str());
                names.push(kept);
                kept
            }
        }
    });
    put(owner, name, other.map(Replacement::Sound));
    let what = match other {
        Some(other) => format!("a plugin has Phoenix play its sound {other} for its sound {name}"),
        None => format!("the sound {name} is Phoenix's again"),
    };
    crate::log("sounds", "INFO", &what);
    Ok(())
}

/// Sets or, with `None`, removes one generation's replacement of `name`.
fn put(owner: u64, name: &str, replacement: Option<Replacement>) {
    let mut owned = OWNED.write().unwrap_or_else(PoisonError::into_inner);
    let sounds = owned.entry(owner).or_default();
    match replacement {
        Some(replacement) => sounds.insert(name.to_owned(), replacement),
        None => sounds.remove(name),
    };
    if sounds.is_empty() {
        owned.remove(&owner);
    }
    ANY.store(!owned.is_empty(), Ordering::Release);
}

/// Gives back every sound an unloaded plugin replaced.
pub(crate) fn revoke(owner: u64) {
    let mut owned = OWNED.write().unwrap_or_else(PoisonError::into_inner);
    if owned.remove(&owner).is_some() {
        ANY.store(!owned.is_empty(), Ordering::Release);
        drop(owned);
        crate::log("sounds", "INFO", "a plugin's sounds are Phoenix's again");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAV: &[u8] = b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0";

    #[test]
    fn the_newest_plugin_wins_and_unloading_gives_sounds_back() {
        let other = b"OggS\0\x02\0\0".as_slice();
        set(9001, "message1", WAV).unwrap();
        assert_eq!(replacement(b"message1"), Some(Replacement::File(WAV)));
        set(9002, "message1", other).unwrap();
        assert_eq!(replacement(b"message1"), Some(Replacement::File(other)));
        assert_eq!(replacement(b"mute"), None);
        revoke(9002);
        assert_eq!(replacement(b"message1"), Some(Replacement::File(WAV)));
        set(9001, "message1", b"").unwrap();
        assert_eq!(replacement(b"message1"), None);
    }

    #[test]
    fn a_sound_can_be_another_of_phoenixs_sounds() {
        alias(9004, "call_ringing", "call_ringing_beat").unwrap();
        assert_eq!(replacement(b"call_ringing"), Some(Replacement::Sound("call_ringing_beat")));
        alias(9005, "call_ringing", "call_ringing_beat").unwrap();
        let (Some(Replacement::Sound(first)), Some(Replacement::Sound(second))) = (
            OWNED.read().unwrap()[&9004].get("call_ringing").copied(),
            OWNED.read().unwrap()[&9005].get("call_ringing").copied(),
        ) else {
            panic!("both point at a sound");
        };
        // The name is kept once.
        assert_eq!(first.as_ptr(), second.as_ptr());
        revoke(9005);
        alias(9004, "call_ringing", "").unwrap();
        assert_eq!(replacement(b"call_ringing"), None);
        for (name, other) in [("call_ringing", "call_ringing"), ("call_ringing", "../x"), ("Call", "message1")] {
            assert_eq!(alias(9004, name, other), Err(Refused::Invalid), "{name} {other}");
        }
    }

    #[test]
    fn only_sound_files_under_plain_names_are_taken() {
        assert_eq!(set(9003, "message1", b"MZ\x90\0not a sound"), Err(Refused::Invalid));
        assert_eq!(set(9003, "../message1", WAV), Err(Refused::Invalid));
        assert_eq!(set(9003, "Message1", WAV), Err(Refused::Invalid));
        // Nothing was kept for this owner. `replacement` is not asked: the
        // table is shared, and another test sets message1 at the same time.
        assert!(OWNED.read().unwrap().get(&9003).is_none_or(HashMap::is_empty));
    }

    #[test]
    fn a_file_given_again_is_kept_once() {
        let first = keep(b"fLaC first file").unwrap();
        let again = keep(b"fLaC first file").unwrap();
        assert_eq!(first.as_ptr(), again.as_ptr());
        assert_ne!(keep(b"fLaC other file").unwrap().as_ptr(), first.as_ptr());
    }

    #[test]
    fn finds_the_sound_loader_on_every_windows_build() {
        let builds = protoncord_hook::builds::all().into_iter().filter(|(target, _)| target == "win-x64").chain(
            std::env::var_os("LOCALAPPDATA")
                .map(|local| std::path::PathBuf::from(local).join(r"DiscordPhoenix\app\Discord.exe"))
                .filter(|path| path.is_file())
                .map(|path| ("installed".to_owned(), path)),
        );
        for (target, path) in builds {
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let site = loader(&image).unwrap_or_else(|error| panic!("{target}: {error}"));
            check(&image, &[site]).unwrap_or_else(|error| panic!("{target}: {error}"));
            eprintln!("{target}: sound loader {:x}", site - image.base());
        }
    }
}
