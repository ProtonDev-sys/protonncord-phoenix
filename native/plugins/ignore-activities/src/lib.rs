//! IgnoreActivities: Vencord's plugin of the same name for Phoenix. Chosen
//! games and activities are left out of the presence Phoenix sends, so
//! others do not see them; Phoenix itself still knows about them.
//!
//! The page has a switch for each activity that runs or ran lately, one
//! for each type (all Playing, Streaming, Listening, Watching or Competing
//! activities), and a field to hide one by name before it ever runs. The
//! custom status is never hidden.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    known::List,
    presence::{self, COMPETING, CUSTOM_STATUS, LISTENING, PLAYING, STREAMING, WATCHING},
};
use serde_json::Value;
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

const TITLE: &str = "IgnoreActivities";
const DESCRIPTION: &str = "Hides chosen games and activities from your status.";
/// Where the activities are kept, apart from the options.
const NAMESPACE: &str = "activities";
const LIST: &[u8] = b"list";
/// The most activities listed that are not hidden.
const RECENT: usize = 20;
/// The field that hides an activity by name.
const ANOTHER: &str = "another";

/// Each type's switch, and the type.
const TYPES: &[(&str, u64)] =
    &[("playing", PLAYING), ("streaming", STREAMING), ("listening", LISTENING), ("watching", WATCHING), ("competing", COMPETING)];

const OPTIONS: &[Opt] = &[
    Opt::section("Hide every", ""),
    Opt::switch("playing", "Playing", "", false),
    Opt::switch("streaming", "Streaming", "", false),
    Opt::switch("listening", "Listening", "", false),
    Opt::switch("watching", "Watching", "", false),
    Opt::switch("competing", "Competing", "", false),
];

/// The names and application IDs hidden before the page had a row for each.
fn listed(text: &str) -> List<bool> {
    let mut list = List::new(RECENT);
    for name in text.split(',').rev() {
        list.set(name, true);
    }
    list
}

/// Whether to leave `activity` out, given the types hidden and the list.
fn hidden(activity: &Value, types: &[u64], list: &List<bool>) -> bool {
    let kind = presence::kind(activity);
    kind != CUSTOM_STATUS && (types.contains(&kind) || list.find(activity).is_some_and(|known| known.setting))
}

/// The activities' rows, over the types'. One of a type that is hidden
/// whole has nothing to switch, and is left out.
fn rows(list: &List<bool>, types: &[u64]) -> Vec<Row> {
    let mut rows = vec![Row::Section { title: "Hide".into(), subtitle: String::new() }];
    rows.extend(list.shown().filter(|known| known.kind.is_none_or(|kind| !types.contains(&kind))).map(|known| {
        Row::Switch { id: known.row(), title: known.name.clone(), subtitle: String::new(), checked: known.setting }
            .tagged(if list.runs(known) { "Now" } else { "" })
    }));
    if rows.len() == 1 {
        rows.push(Row::Text { title: "What you play or listen to shows here".into(), subtitle: String::new() });
    }
    rows.push(Row::Field {
        id: ANOTHER.into(),
        title: "Another".into(),
        subtitle: String::new(),
        value: String::new(),
        hint: "Its name".into(),
        search: false,
    });
    rows
}

struct Shared {
    host: Host,
    options: Options,
    list: Mutex<List<bool>>,
    /// Held while the list is written: a second writer is refused.
    saving: Mutex<()>,
}

impl Shared {
    fn load(host: Host) -> Result<Self, Status> {
        let saved = host.storage()?.begin_read(NAMESPACE)?.get(LIST)?;
        let list = match saved {
            Some(saved) => List::read(&saved, RECENT),
            // The names were one line of text among the options.
            None => {
                let names = host.storage()?.begin_read("options")?.get(b"names")?.unwrap_or_default();
                listed(&String::from_utf8_lossy(&names))
            }
        };
        Ok(Self { host, options: Options::load(host, OPTIONS)?, list: Mutex::new(list), saving: Mutex::new(()) })
    }

    fn list(&self) -> MutexGuard<'_, List<bool>> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self) -> Result<(), Status> {
        let _one = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = self.list().saved();
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        write.put(LIST, saved)?;
        write.commit()
    }

    fn types(&self) -> Vec<u64> {
        TYPES.iter().filter(|(id, _)| self.options.on(id)).map(|&(_, kind)| kind).collect()
    }

    /// The hook: the presence without the hidden activities.
    fn filter(self: &Arc<Self>, json: &str) -> Option<String> {
        let types = self.types();
        let mut activities = presence::activities(json);
        let mut list = self.list();
        let known = list.known.clone();
        let shows = list.meet(&activities);
        let save = list.known != known;
        let before = activities.len();
        activities.retain(|activity| !hidden(activity, &types, &list));
        drop(list);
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
        (activities.len() != before).then(|| presence::answer(activities))
    }

    fn show(&self) {
        let rows = rows(&self.list(), &self.types());
        let _ = self.options.set_rows(rows, Vec::new());
    }

    /// Hides or shows what the event says. Returns whether anything changed.
    fn change(&self, id: &str, value: u8) -> Result<bool, Status> {
        if id == ANOTHER {
            let typed = self.options.settings().input_text(ANOTHER, 0)?;
            if typed.trim().is_empty() {
                return Ok(false);
            }
            self.list().set(&typed, true);
        } else {
            let mut list = self.list();
            match list.of_row(id) {
                Some(known) => known.setting = value != 0,
                None => {
                    drop(list);
                    return self.options.handle(id, value);
                }
            }
        }
        self.save()?;
        let hidden = self.list().known.iter().filter(|known| known.setting).count();
        self.host.log(LogLevel::INFO, &format!("{hidden} activities are hidden by name"));
        Ok(true)
    }

    fn event(&self, id: &str, value: u8) {
        match self.change(id, value) {
            Ok(false) => return,
            Ok(true) => self.options.set_notice(""),
            Err(_) => self.options.set_notice("That could not be saved."),
        }
        self.show();
        // The presence again, now without what is hidden.
        if let Ok(presence) = self.host.presence() {
            let _ = presence.refresh();
        }
    }
}

struct IgnoreActivities {
    shared: Arc<Shared>,
}

impl Plugin for IgnoreActivities {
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
        shared.host.presence()?.set(move |sent| hook.filter(sent.json))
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
    type: IgnoreActivities,
    id: "protonncord.ignore-activities",
    name: "IgnoreActivities",
    version: "0.1.0",
    capabilities: ["presence", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hides_by_type_or_name_but_never_the_custom_status() {
        let list = listed("Chess, Probe Game,, 356875570916753438");
        assert!(hidden(&json!({"name": "probe game", "type": 0}), &[], &list));
        assert!(hidden(&json!({"name": "Minecraft", "type": 0, "application_id": "356875570916753438"}), &[], &list));
        assert!(!hidden(&json!({"name": "Other", "type": 0}), &[], &list));
        assert!(hidden(&json!({"name": "Spotify", "type": 2}), &[LISTENING], &List::new(RECENT)));
        assert!(!hidden(&json!({"name": "Probe Game", "type": 4}), &[CUSTOM_STATUS], &list));
    }

    #[test]
    fn the_page_has_a_switch_for_each_that_its_type_does_not_hide() {
        let mut list = listed("Chess");
        list.meet(&[json!({"name": "Tetris", "type": 0}), json!({"name": "Tune", "type": 2})]);
        let titles = |types: &[u64]| -> Vec<(String, bool)> {
            rows(&list, types)
                .into_iter()
                .filter_map(|row| match row {
                    Row::Tagged(_, row) => match *row {
                        Row::Switch { title, checked, .. } => Some((title, checked)),
                        _ => None,
                    },
                    Row::Switch { title, checked, .. } => Some((title, checked)),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(titles(&[]), [("Tune".to_owned(), false), ("Tetris".to_owned(), false), ("Chess".to_owned(), true)]);
        assert_eq!(titles(&[LISTENING]), [("Tetris".to_owned(), false), ("Chess".to_owned(), true)]);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = manifest["settings"]["items"].as_array().unwrap();
        assert_eq!(items[1]["id"], ANOTHER);
        for (index, (id, _)) in TYPES.iter().enumerate() {
            assert_eq!(items[index + 3]["id"], *id);
        }
        assert_eq!(manifest["capabilities"], json!(["presence", "settings", "storage", "tasks"]));
    }
}
