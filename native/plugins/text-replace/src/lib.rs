//! TextReplace: Vencord's plugin of the same name for Phoenix. The messages
//! you send, and edit if you like, are changed by your own find-and-replace
//! rules before they leave.
//!
//! The rules are in `rules.json` in the plugin's data folder, which the
//! settings page opens in Notepad:
//!
//! ```json
//! {
//!   "strings": [
//!     { "find": "brb", "replace": "be right back", "only_if_includes": "" }
//!   ],
//!   "regexes": [
//!     { "find": "/(\\d+) ?km\\b/gi", "replace": "$1 kilometres", "only_if_includes": "" }
//!   ]
//! }
//! ```
//!
//! `find` and `replace` are needed; `only_if_includes` (apply the rule only
//! when the message has this text), `name` and `enabled` (default true) are
//! not. A regex is written as JavaScript writes it, `/pattern/flags`, with
//! the flags `g` (every match, not only the first), `i`, `m` and `s`; without
//! slashes it is global. Replacements take JavaScript's `$1`, `$<name>`,
//! `$&` and `$$`, and a typed `\n` is a line break. String rules run first,
//! then regex rules, each in file order. Saved changes apply within seconds.

mod rules;

use protoncord_phoenix_api::{
    Desktop, Host, LogLevel, PcStr, Plugin, Status, TaskHandle, TimerAction, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::edit_content;
use rules::Rules;
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::{Duration, SystemTime},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Rules", ""),
    Opt::switch("edits", "Edited messages", "Apply the rules when you edit a message", true),
];

/// The largest rules file read.
const FILE_LIMIT: u64 = 1024 * 1024;

/// Channels the original leaves alone, where people share and ask for
/// rules or for help: Vencord's rules channel, Equicord's requests channel,
/// and both support channels.
const EXEMPT_CHANNELS: &[u64] = &[1102784112584040479, 1419347113745059961, 1297590739911573585, 1026515880080842772];

/// A file's size and time, or `None` while there is no such file.
type Stamp = Option<(u64, Option<SystemTime>)>;

struct Shared {
    host: Host,
    options: Options,
    desktop: Desktop,
    path: PathBuf,
    rules: RwLock<Arc<Rules>>,
    /// The rules file's stamp when the timer last looked.
    seen: Mutex<Option<Stamp>>,
}

struct TextReplace {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Shared {
    fn rules(&self) -> Arc<Rules> {
        Arc::clone(&self.rules.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether the rules file is another than when this was last asked, by
    /// its size and time; the first asking always says so.
    fn file_changed(&self) -> bool {
        let stamp = fs::metadata(&self.path).ok().map(|meta| (meta.len(), meta.modified().ok()));
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).replace(stamp) != Some(stamp)
    }

    /// Reads the rules file again and shows what it holds.
    fn reload(&self) {
        let rules = match read(&self.path) {
            Ok(Some(text)) => Rules::parse(&text),
            Ok(None) => Rules::default(),
            Err(detail) => Rules::failed("Rules file", detail.into()),
        };
        let active = match rules.active() {
            0 => "None active".to_owned(),
            count => format!("{count} active"),
        };
        let mut rows = vec![Row::Button {
            id: "edit".into(),
            title: rules::FILE.into(),
            subtitle: active,
            label: "Edit rules".into(),
        }];
        if let Some(problem) = &rules.problem {
            rows.push(Row::Text { title: problem.title.into(), subtitle: problem.detail.clone() });
        }
        *self.rules.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(rules);
        let _ = self.options.set_extra(rows);
    }

    /// Opens the rules file in Notepad, writing the starter rules first if
    /// there is none.
    fn edit(&self) {
        let opened = write_starter(&self.path).is_ok() && self.desktop.edit_file(rules::FILE).is_ok();
        self.options.set_notice(if opened { "" } else { "Could not open rules.json." });
    }

    fn event(&self, id: &str, value: u8) {
        if id == "edit" {
            self.edit();
        } else {
            let _ = self.options.handle(id, value);
        }
    }
}

/// The rules file's text, or `None` while there is no file.
fn read(path: &Path) -> Result<Option<String>, &'static str> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not read rules.json."),
    };
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes).map_err(|_| "Could not read rules.json.")?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err("rules.json is larger than 1 MB.");
    }
    String::from_utf8(bytes).map(Some).map_err(|_| "rules.json is not UTF-8 text.")
}

fn write_starter(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(mut file) => file.write_all(rules::STARTER.as_bytes()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

impl Plugin for TextReplace {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            desktop: host.desktop()?,
            path: host.data_dir()?.join(rules::FILE),
            rules: RwLock::new(Arc::new(Rules::default())),
            seen: Mutex::new(None),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        if write_starter(&shared.path).is_err() {
            shared.host.log(LogLevel::WARN, "could not write the starter rules.json");
        }
        shared.options.publish("TextReplace", "Replaces text in the messages you send, by your own rules.")?;
        shared.file_changed();
        shared.reload();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let hook = Arc::clone(shared);
        shared.host.send_hooks()?.set(move |outgoing| {
            if EXEMPT_CHANNELS.contains(&outgoing.channel) || (outgoing.message != 0 && !hook.options.on("edits")) {
                return None;
            }
            let rules = hook.rules();
            if rules.active() == 0 {
                return None;
            }
            edit_content(outgoing.body, |content| rules.apply(content))
        })?;
        // Saved edits to the rules apply without a reload button.
        let watcher = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(2), Duration::from_secs(2), move || {
            if watcher.file_changed() {
                watcher.reload();
            }
            TimerAction::Continue
        })?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
        }
    });
}

export_plugin! {
    type: TextReplace,
    id: "protonncord.text-replace",
    name: "TextReplace",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage", "desktop", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_starter_is_written_once_and_read_back() {
        let folder = std::env::temp_dir().join(format!("text-replace-test-{}", std::process::id()));
        let path = folder.join(rules::FILE);
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(read(&path), Ok(None));
        write_starter(&path).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some(rules::STARTER));
        fs::write(&path, "{}").unwrap();
        write_starter(&path).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("{}"));
        fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(read(&path), Err("rules.json is not UTF-8 text."));
        let _ = fs::remove_dir_all(&folder);
    }
}
