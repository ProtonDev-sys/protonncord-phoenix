//! RpcEditor: Equicord's RPCEditor for Phoenix. Changes the type and text of
//! any activity your profile shows, such as a game shown as "Listening to"
//! with a name of your own.
//!
//! The edits are in `edits.json` in the plugin's data folder, which the
//! settings page opens in Notepad:
//!
//! ```json
//! { "apps": [ { "app": "1234567890", "type": "Listening", "name": ":name: soundtrack",
//!   "details": "", "state": "null", "large_image": "", "large_text": "",
//!   "small_image": "", "small_text": "", "stream": "", "no_images": false,
//!   "no_time": false, "enabled": true } ] }
//! ```
//!
//! `app` is the application ID, as the original takes, or the activity's
//! name. An empty field leaves the activity's own; `null` takes it away;
//! `:name:`, `:details:`, `:state:`, `:large_image:`, `:large_text:`,
//! `:small_image:` and `:small_text:` are the activity's own. `stream` is the
//! link of a Streaming activity. The page lists the activities shown now,
//! with their application IDs. Saved changes apply within seconds.

mod edits;

use edits::Edits;
use protoncord_phoenix_api::{
    Desktop, Host, LogLevel, PcStr, Plugin, Status, TaskHandle, TimerAction, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::presence::{self, CUSTOM_STATUS};
use serde_json::Value;
use std::{
    ffi::c_void,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::{Duration, SystemTime},
};

const OPTIONS: &[Opt] = &[Opt::section("Edits", "")];

/// The largest edits file read.
const FILE_LIMIT: u64 = 1024 * 1024;

/// A file's size and time, or `None` while there is no such file.
type Stamp = Option<(u64, Option<SystemTime>)>;

/// An activity as the page lists it: its type, name and application.
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    kind: u64,
    name: String,
    app: Option<String>,
}

/// The activities a presence shows, for the page.
fn seen(activities: &[Value]) -> Vec<Seen> {
    activities
        .iter()
        .filter(|activity| presence::kind(activity) != CUSTOM_STATUS)
        .map(|activity| Seen {
            kind: presence::kind(activity),
            name: presence::name(activity).to_owned(),
            app: activity.get("application_id").and_then(Value::as_str).map(str::to_owned),
        })
        .collect()
}

fn kind_name(kind: u64) -> &'static str {
    match kind {
        0 => "Playing",
        1 => "Streaming",
        2 => "Listening",
        3 => "Watching",
        5 => "Competing",
        _ => "Other",
    }
}

/// The page's rows for the activities shown now.
fn seen_rows(seen: &[Seen]) -> Vec<Row> {
    let mut rows = vec![Row::Section {
        title: "Activities now".into(),
        subtitle: "Give an edit the application ID, or the name".into(),
    }];
    if seen.is_empty() {
        rows.push(Row::Text { title: "None".into(), subtitle: "No game or other activity is shown".into() });
    }
    for activity in seen {
        let app = match &activity.app {
            Some(app) => format!("application {app}"),
            None => "no application ID".into(),
        };
        rows.push(Row::Text { title: activity.name.clone(), subtitle: format!("{}, {app}", kind_name(activity.kind)) });
    }
    rows
}

struct Shared {
    host: Host,
    options: Options,
    desktop: Desktop,
    path: PathBuf,
    edits: RwLock<Arc<Edits>>,
    /// The edits file's stamp when the timer last looked.
    stamp: Mutex<Option<Stamp>>,
    /// The activities the last presence had before the edits, and those the
    /// page lists.
    seen: Mutex<(Vec<Seen>, Option<Vec<Seen>>)>,
}

struct RpcEditor {
    shared: Arc<Shared>,
    timer: Option<TaskHandle>,
}

impl Shared {
    fn edits(&self) -> Arc<Edits> {
        Arc::clone(&self.edits.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether the edits file is another than when this was last asked; the
    /// first asking always says so.
    fn file_changed(&self) -> bool {
        let stamp = fs::metadata(&self.path).ok().map(|meta| (meta.len(), meta.modified().ok()));
        self.stamp.lock().unwrap_or_else(PoisonError::into_inner).replace(stamp) != Some(stamp)
    }

    /// Reads the edits file again, shows what it holds, and sends the
    /// presence again with them.
    fn reload(&self) {
        let edits = match read(&self.path) {
            Ok(Some(text)) => Edits::parse(&text),
            Ok(None) => Edits::default(),
            Err(problem) => Edits { list: Vec::new(), problem: Some(problem.into()) },
        };
        *self.edits.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(edits);
        self.show();
        if let Ok(presence) = self.host.presence() {
            let _ = presence.refresh();
        }
    }

    /// Publishes the page's rows: the file, then the activities now.
    fn show(&self) {
        let edits = self.edits();
        let active = match edits.active() {
            0 => "None active".to_owned(),
            1 => "1 active".to_owned(),
            count => format!("{count} active"),
        };
        let mut rows = vec![Row::Button { id: "edit".into(), title: edits::FILE.into(), subtitle: active, label: "Edit".into() }];
        if let Some(problem) = &edits.problem {
            rows.push(Row::Text { title: "Not all of edits.json is used".into(), subtitle: problem.clone() });
        }
        let seen = {
            let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            seen.1 = Some(seen.0.clone());
            seen.0.clone()
        };
        rows.extend(seen_rows(&seen));
        let _ = self.options.set_extra(rows);
    }

    /// Shows the activities again when the presence brought others.
    fn show_if_seen_changed(&self) {
        let changed = {
            let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            seen.1.as_ref() != Some(&seen.0)
        };
        if changed {
            self.show();
        }
    }

    fn edit(&self) {
        let opened = write_starter(&self.path).is_ok() && self.desktop.edit_file(edits::FILE).is_ok();
        self.options.set_notice(if opened { "" } else { "Could not open edits.json." });
    }
}

/// The edits file's text, or `None` while there is no file.
fn read(path: &Path) -> Result<Option<String>, &'static str> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Could not read edits.json."),
    };
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes).map_err(|_| "Could not read edits.json.")?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err("edits.json is larger than 1 MB.");
    }
    String::from_utf8(bytes).map(Some).map_err(|_| "edits.json is not UTF-8 text.")
}

fn write_starter(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(mut file) => file.write_all(edits::STARTER.as_bytes()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

impl Plugin for RpcEditor {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            desktop: host.desktop()?,
            path: host.data_dir()?.join(edits::FILE),
            edits: RwLock::new(Arc::new(Edits::default())),
            stamp: Mutex::new(None),
            seen: Mutex::new((Vec::new(), None)),
        };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        if write_starter(&shared.path).is_err() {
            shared.host.log(LogLevel::WARN, "could not write the starter edits.json");
        }
        shared.options.publish("RpcEditor", "Changes the type and text of the activities your profile shows.")?;
        shared.file_changed();
        shared.reload();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let hook = Arc::clone(shared);
        shared.host.presence()?.set(move |sent| {
            let mut activities = presence::activities(sent.json);
            hook.seen.lock().unwrap_or_else(PoisonError::into_inner).0 = seen(&activities);
            hook.edits().apply(&mut activities).then(|| presence::answer(activities))
        })?;
        // Saved edits apply without a reload button, and the page follows
        // the activities shown.
        let watcher = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(Duration::from_secs(2), Duration::from_secs(2), move || {
            if watcher.file_changed() {
                watcher.reload();
            } else {
                watcher.show_if_seen_changed();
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
            if id == "edit" {
                shared.edit();
            } else {
                let _ = shared.options.handle(id, value);
            }
        }
    });
}

export_plugin! {
    type: RpcEditor,
    id: "protonncord.rpc-editor",
    name: "RpcEditor",
    version: "0.1.0",
    capabilities: ["presence", "settings", "storage", "desktop", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_page_lists_activities_but_the_custom_status() {
        let shown = seen(&[
            json!({"name": "Custom Status", "type": 4}),
            json!({"name": "Chess", "type": 0, "application_id": "123"}),
            json!({"name": "Spotify", "type": 2}),
        ]);
        assert_eq!(shown.len(), 2);
        let rows = seen_rows(&shown);
        let Row::Text { subtitle, .. } = &rows[1] else { panic!("not text") };
        assert_eq!(subtitle, "Playing, application 123");
        let Row::Text { subtitle, .. } = &rows[2] else { panic!("not text") };
        assert_eq!(subtitle, "Listening, no application ID");
        assert_eq!(seen_rows(&[]).len(), 2);
    }

    #[test]
    fn the_starter_is_written_once() {
        let folder = std::env::temp_dir().join(format!("rpc-editor-test-{}", std::process::id()));
        let path = folder.join(edits::FILE);
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(read(&path), Ok(None));
        write_starter(&path).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some(edits::STARTER));
        fs::write(&path, "{}").unwrap();
        write_starter(&path).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("{}"));
        let _ = fs::remove_dir_all(&folder);
    }
}
