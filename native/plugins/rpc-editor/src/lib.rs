//! RpcEditor: Equicord's RPCEditor for Phoenix. Changes the type and text of
//! any activity your profile shows, such as a game shown as "Listening to"
//! with a name of your own.
//!
//! The page has a row for each activity that runs or ran lately. It folds
//! open on what the activity is shown as: its type, name, lines, pictures
//! and time, each empty field saying what the activity's own is. The custom
//! status is never changed.

mod edits;
mod page;

use edits::{Edit, FIELDS, RECENT};
use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{known::List, presence};
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::c_void,
    fs,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

const TITLE: &str = "RpcEditor";
const DESCRIPTION: &str = "Changes the type and text of the activities your profile shows.";
const OPTIONS: &[Opt] = &[];
const NAMESPACE: &str = "edits";
const LIST: &[u8] = b"list";
/// The file in the plugin's data folder that held the edits before the page
/// did, and what it is called once they were taken over.
const FILE: &str = "edits.json";
const TAKEN: &str = "edits.imported.json";

struct Shared {
    host: Host,
    options: Options,
    /// The activities with their edits, and each as it last came, by its
    /// row: what a game says of itself is held while Discord runs, not kept.
    list: Mutex<(List<Edit>, HashMap<String, Value>)>,
    /// Held while the list is written: a second writer is refused.
    saving: Mutex<()>,
}

/// Whether the page shows anything else for `after` than for `before`.
fn differs(before: Option<&Value>, after: &Value) -> bool {
    before.is_none_or(|before| FIELDS.iter().any(|&field| edits::own(before, field) != edits::own(after, field)))
}

impl Shared {
    fn load(host: Host) -> Result<Self, Status> {
        let saved = host.storage()?.begin_read(NAMESPACE)?.get(LIST)?;
        let (list, file) = match saved {
            Some(saved) => (List::read(&saved, RECENT), None),
            None => {
                let path = host.data_dir().ok().map(|folder| folder.join(FILE));
                match path.as_ref().and_then(|path| fs::read_to_string(path).ok()) {
                    Some(text) => (edits::from_file(&text), path),
                    None => (List::new(RECENT), None),
                }
            }
        };
        let shared = Self {
            host,
            options: Options::load(host, OPTIONS)?,
            list: Mutex::new((list, HashMap::new())),
            saving: Mutex::new(()),
        };
        if let Some(path) = file {
            shared.save()?;
            let _ = fs::rename(&path, path.with_file_name(TAKEN));
            host.log(LogLevel::INFO, "took over the edits in edits.json");
        }
        Ok(shared)
    }

    fn list(&self) -> MutexGuard<'_, (List<Edit>, HashMap<String, Value>)> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self) -> Result<(), Status> {
        let _one = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = self.list().0.saved();
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        write.put(LIST, saved)?;
        write.commit()
    }

    fn show(&self) {
        let rows = {
            let list = self.list();
            page::rows(&list.0, &list.1)
        };
        let _ = self.options.set_extra(rows);
    }

    /// The hook: the presence with the edits made.
    fn edit(self: &Arc<Self>, json: &str) -> Option<String> {
        let mut activities = presence::activities(json);
        let mut held = self.list();
        let (list, originals) = &mut *held;
        let known = list.known.clone();
        let mut shows = list.meet(&activities);
        let save = list.known != known;
        for activity in &activities {
            let Some(row) = list.find(activity).map(|known| known.row()) else { continue };
            shows |= differs(originals.get(&row), activity);
            originals.insert(row, activity.clone());
        }
        originals.retain(|row, _| list.of_row(row).is_some());
        let changed = edits::apply(list, &mut activities);
        drop(held);
        if shows && let Ok(tasks) = self.host.tasks() {
            // Off the hook, which must be quick.
            let shared = Arc::clone(self);
            let task = tasks.spawn(move || {
                if save && let Err(status) = shared.save() {
                    shared.host.log(LogLevel::WARN, &format!("the activities could not be saved: {status:?}"));
                }
                shared.show();
            });
            if let Ok(task) = task {
                task.detach();
            }
        }
        changed.then(|| presence::answer(activities))
    }

    fn event(&self, id: &str, value: u8) {
        let Some((row, part)) = page::row_of(id) else { return };
        // Nothing, for a row that is not a field.
        let typed = part.and_then(|_| self.options.settings().input_text(id, 0).ok());
        let problem = {
            let mut list = self.list();
            let Some(known) = list.0.of_row(row) else { return };
            if !page::change(known, part, value, || typed) {
                return;
            }
            page::problem(known)
        };
        self.options.set_notice(if self.save().is_ok() { problem } else { "That could not be saved." });
        self.show();
        if let Ok(presence) = self.host.presence() {
            let _ = presence.refresh();
        }
    }
}

struct RpcEditor {
    shared: Arc<Shared>,
}

impl Plugin for RpcEditor {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared::load(host)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let hook = Arc::clone(shared);
        shared.host.presence()?.set(move |sent| hook.edit(sent.json))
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
    type: RpcEditor,
    id: "protonncord.rpc-editor",
    name: "RpcEditor",
    version: "0.1.0",
    capabilities: ["presence", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_page_follows_an_activitys_text_and_not_its_time() {
        let before = json!({"name": "Chess", "details": "Winning", "timestamps": {"start": 1}});
        assert!(differs(None, &before));
        assert!(!differs(Some(&before), &json!({"name": "Chess", "details": "Winning", "timestamps": {"start": 2}})));
        assert!(differs(Some(&before), &json!({"name": "Chess", "details": "Losing"})));
    }

    #[test]
    fn the_manifest_names_the_plugin_and_no_longer_opens_files() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["capabilities"], json!(["presence", "settings", "storage", "tasks"]));
        assert_eq!(manifest["permissions"], json!({"discord": ["requests"]}));
    }
}
