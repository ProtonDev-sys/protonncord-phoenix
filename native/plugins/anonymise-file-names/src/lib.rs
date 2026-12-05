//! AnonymiseFileNames: Vencord's plugin of the same name for Phoenix. The
//! files you send get random names, a name of your choosing or the time
//! they are sent, and keep their extension.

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
const OPTIONS: &[Opt] = &[
    Opt::section("Names", ""),
    Opt::text("length", "Length", "How many random letters and digits a name has", "7"),
    Opt::text("fixed", "Same name", "Every file gets this name instead, such as image", ""),
    Opt::switch("time", "Name by the time", "The time it is sent, in milliseconds, instead of random letters", false),
];
const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
/// The most random letters a name gets.
const MOST_LETTERS: usize = 64;

/// How a file is named.
enum Naming {
    Random(usize),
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
        Naming::Random(count) => random_letters(*count),
        Naming::Fixed(fixed) => fixed.clone(),
        Naming::Time(millis) => millis.to_string(),
    };
    format!("{stem}{}", extension(name))
}

struct AnonymiseFileNames {
    host: Host,
    options: Arc<Options>,
}

fn naming(options: &Options) -> Naming {
    let fixed = options.text("fixed");
    if !fixed.is_empty() && is_upload_name(&fixed) {
        return Naming::Fixed(fixed);
    }
    if options.on("time") {
        return Naming::Time(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis()));
    }
    let length = options.text("length").trim().parse::<usize>().unwrap_or(7);
    Naming::Random(length.clamp(1, MOST_LETTERS))
}

impl Plugin for AnonymiseFileNames {
    fn new(host: Host) -> Result<Self, Status> {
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
    capabilities: ["uploads", "settings", "storage", "desktop"]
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
        let name = renamed("secret plans.pdf", &Naming::Random(7));
        assert_eq!(name.len(), 11);
        assert!(name.ends_with(".pdf"));
        assert!(name[..7].bytes().all(|byte| LETTERS.contains(&byte)));
        assert_ne!(renamed("x.pdf", &Naming::Random(12)), renamed("x.pdf", &Naming::Random(12)));
    }
}
