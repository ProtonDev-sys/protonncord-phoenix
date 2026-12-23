//! AnonymiseFileNames: Vencord's plugin of the same name for Phoenix. The
//! files you send get random names, the time they are sent or one name for
//! all of them, and keep their extension.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Replacement, Status, export_plugin, is_upload_name,
    options::{Opt, Options},
};
use std::{
    collections::hash_map::RandomState,
    ffi::c_void,
    hash::{BuildHasher, Hasher},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "AnonymiseFileNames";
const DESCRIPTION: &str = "Gives the files you send random names.";
const RANDOM: &str = "Random letters";
const TIME: &str = "Time sent";
const FIXED: &str = "One name";
/// The one name until another is typed.
const USUAL_NAME: &str = "image";
const OPTIONS: &[Opt] = &[
    Opt::choice("names", "File names", "", &[RANDOM, TIME, FIXED], RANDOM),
    Opt::only("names", FIXED),
    Opt::field("fixed", "Name", USUAL_NAME, ""),
];
const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
/// How many random letters a name gets.
const LENGTH: usize = 7;

/// The choice in place of what an earlier version saved: a name, which won
/// when there was one, and a switch for the time.
fn chosen_before(fixed: Option<&[u8]>, time: Option<&[u8]>) -> Option<&'static str> {
    match (fixed, time) {
        (Some(name), _) if !name.is_empty() => Some(FIXED),
        (_, Some([1])) => Some(TIME),
        _ => None,
    }
}

/// Saves that choice once, before the options are read.
fn take_over(host: Host) -> Result<(), Status> {
    let storage = host.storage()?;
    let saved = storage.begin_read("options")?;
    if saved.get("names")?.is_some() {
        return Ok(());
    }
    let names = chosen_before(saved.get("fixed")?.as_deref(), saved.get("time")?.as_deref());
    drop(saved);
    let Some(names) = names else { return Ok(()) };
    let mut write = storage.begin_write("options")?;
    write.put("names", names.as_bytes())?;
    write.commit()
}

/// How a file is named.
enum Naming {
    Random,
    Fixed(String),
    Time(u128),
}

/// The part of a file's name kept: its extension with the dot, `.tar.gz`
/// and the like whole. Nothing for a name without one.
fn extension(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    if let Some(at) = lower.rfind(".tar.")
        && at > 0
        && lower[at + 5..].chars().all(|c| c.is_ascii_alphanumeric())
        && at + 5 < lower.len()
    {
        return &name[at..];
    }
    match name.rfind('.') {
        Some(at) if at > 0 && at + 1 < name.len() => &name[at..],
        _ => "",
    }
}

fn random_letters(count: usize) -> String {
    let state = RandomState::new();
    (0..count)
        .map(|index| {
            let mut hasher = state.build_hasher();
            hasher.write_usize(index);
            hasher.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_nanos()));
            LETTERS[(hasher.finish() % LETTERS.len() as u64) as usize] as char
        })
        .collect()
}

/// The new name of a file called `name`.
fn renamed(name: &str, naming: &Naming) -> String {
    let stem = match naming {
        Naming::Random => random_letters(LENGTH),
        Naming::Fixed(fixed) => fixed.clone(),
        Naming::Time(millis) => millis.to_string(),
    };
    format!("{stem}{}", extension(name))
}

struct AnonymiseFileNames {
    host: Host,
    options: Arc<Options>,
}

/// `typed` as a file may be called: without what Windows refuses in a
/// name, and the usual one when that leaves nothing.
fn file_name(typed: &str) -> String {
    let name: String = typed.chars().filter(|&letter| is_upload_name(&format!("x{letter}"))).collect();
    let name = name.trim();
    if is_upload_name(name) { name.to_owned() } else { USUAL_NAME.to_owned() }
}

fn naming(options: &Options) -> Naming {
    match options.text("names").as_str() {
        FIXED => Naming::Fixed(file_name(&options.text("fixed"))),
        TIME => Naming::Time(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis())),
        _ => Naming::Random,
    }
}

impl Plugin for AnonymiseFileNames {
    fn new(host: Host) -> Result<Self, Status> {
        // Files are named at random when this fails, and it is tried again
        // at the next start.
        let _ = take_over(host);
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.uploads()?.set(move |file| {
            let name = renamed(file.name, &naming(&options));
            is_upload_name(&name).then_some(Replacement { name: Some(name), bytes: None })
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<AnonymiseFileNames>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: AnonymiseFileNames,
    id: "protonncord.anonymise-file-names",
    name: "AnonymiseFileNames",
    version: "0.1.0",
    capabilities: ["uploads", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_keep_their_extension() {
        assert_eq!(extension("holiday photo.PNG"), ".PNG");
        assert_eq!(extension("backup.tar.gz"), ".tar.gz");
        assert_eq!(extension("notes"), "");
        assert_eq!(extension(".gitignore"), "");
        assert_eq!(extension("odd."), "");
        assert_eq!(renamed("a.png", &Naming::Fixed("image".into())), "image.png");
        assert_eq!(renamed("a.tar.xz", &Naming::Time(1700000000000)), "1700000000000.tar.xz");
    }

    #[test]
    fn random_names_have_the_length_asked() {
        let name = renamed("secret plans.pdf", &Naming::Random);
        assert_eq!(name.len(), 11);
        assert!(name.ends_with(".pdf"));
        assert!(name[..7].bytes().all(|byte| LETTERS.contains(&byte)));
        assert_ne!(renamed("x.pdf", &Naming::Random), renamed("x.pdf", &Naming::Random));
    }

    #[test]
    fn one_name_is_made_one_a_file_may_have() {
        assert_eq!(file_name("holiday"), "holiday");
        assert_eq!(file_name(" a/b: c? "), "ab c");
        assert_eq!(file_name(""), "image");
        assert_eq!(file_name("//"), "image");
    }

    #[test]
    fn what_was_set_before_is_chosen() {
        assert_eq!(chosen_before(Some(b"image"), Some(&[1])), Some(FIXED));
        assert_eq!(chosen_before(Some(b""), Some(&[1])), Some(TIME));
        assert_eq!(chosen_before(None, Some(&[0])), None);
    }
}
