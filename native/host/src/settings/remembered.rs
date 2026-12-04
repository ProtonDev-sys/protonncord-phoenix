//! What each plugin's settings page last held.
//!
//! A plugin publishes its page while it runs. Kept here, the page is the
//! same when the plugin is off, starting or being reloaded: its rows stay
//! where they were, and its switches can be changed. What was switched
//! while the plugin was not there to hear of it waits here and is handed to
//! the plugin when it next publishes its page.
//!
//! Pages are kept in `data\.pages\<plugin id>.json`, beside the plugins'
//! own folders and out of every plugin's reach. Only what is a setting is
//! written there: headings, switches and what each button is. A row of
//! text, and the line under a button, say how things stand just now (a
//! conversation's name, a key's fingerprint), and are kept only until
//! Discord closes.
//!
//! A plugin that has never run has no page here. Its manifest may declare
//! one, which is shown instead and becomes the remembered page the first
//! time one of its switches is changed.

use super::{ExtensionPage, PageItem};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{LazyLock, Mutex, PoisonError},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Remembered {
    #[serde(flatten)]
    page: ExtensionPage,
    /// Switches changed while the plugin was away, by row ID.
    #[serde(default)]
    pending: BTreeMap<String, bool>,
}

impl Remembered {
    /// What of it is written to disk: the settings, without what the page
    /// said of how things stood.
    fn kept(&self) -> Self {
        let items = self
            .page
            .items
            .iter()
            .filter_map(|item| match item {
                PageItem::Text { .. } => None,
                PageItem::Button { id, title, label, .. } => {
                    Some(PageItem::Button { id: id.clone(), title: title.clone(), subtitle: String::new(), label: label.clone() })
                }
                other => Some(other.clone()),
            })
            .collect();
        Self { page: ExtensionPage { items, ..self.page.clone() }, pending: self.pending.clone() }
    }

    /// The page as it is to be shown: what was switched since is switched.
    fn shown(&self) -> ExtensionPage {
        let mut page = self.page.clone();
        for item in &mut page.items {
            if let PageItem::Switch { id, checked, .. } = item
                && let Some(&value) = self.pending.get(id)
            {
                *checked = value;
            }
        }
        page
    }

    /// Notes that the switch `item` was set to `value`. `false` if the page
    /// has no such switch.
    fn switch(&mut self, item: &str, value: bool) -> bool {
        let Some(published) = self.page.items.iter().find_map(|row| match row {
            PageItem::Switch { id, checked, .. } if id == item => Some(*checked),
            _ => None,
        }) else {
            return false;
        };
        // Back as the plugin has it, there is nothing to tell it.
        if published == value {
            self.pending.remove(item);
        } else {
            self.pending.insert(item.to_owned(), value);
        }
        true
    }

    /// What is still to be told to a plugin that has just published `page`:
    /// the switches that are not yet as they were left.
    fn due(&self, page: &ExtensionPage) -> Vec<(String, bool)> {
        self.pending
            .iter()
            .filter(|&(item, &value)| {
                page.items.iter().any(
                    |row| matches!(row, PageItem::Switch { id, checked, .. } if id == item && *checked != value),
                )
            })
            .map(|(item, &value)| (item.clone(), value))
            .collect()
    }
}

/// The pages read so far, by plugin ID; `None` for a plugin with none.
static PAGES: LazyLock<Mutex<BTreeMap<String, Option<Remembered>>>> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// A plugin ID is a file name here: only one that can be nothing else is
/// kept.
fn file(id: &str) -> Option<PathBuf> {
    let plain = !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    let home = crate::home_directory().ok()?;
    plain.then(|| home.join("data").join(".pages").join(format!("{id}.json")))
}

fn read(id: &str) -> Option<Remembered> {
    serde_json::from_slice(&fs::read(file(id)?).ok()?).ok()
}

fn write(id: &str, remembered: &Remembered) {
    let Some(path) = file(id) else { return };
    let Ok(bytes) = serde_json::to_vec_pretty(&remembered.kept()) else { return };
    if let Some(folder) = path.parent() {
        let _ = fs::create_dir_all(folder);
    }
    // Beside it, then renamed: a page is never read half written.
    let partial = path.with_extension("json.partial");
    if fs::write(&partial, bytes).is_ok() && fs::rename(&partial, &path).is_err() {
        let _ = fs::remove_file(&partial);
    }
}

/// Runs `change` on what is remembered of `id`'s page and keeps the result,
/// on disk too when it differs.
fn update<T>(id: &str, change: impl FnOnce(&mut Option<Remembered>) -> T) -> T {
    let mut pages = PAGES.lock().unwrap_or_else(PoisonError::into_inner);
    let entry = pages.entry(id.to_owned()).or_insert_with(|| read(id));
    let before = entry.as_ref().map(Remembered::kept);
    let result = change(entry);
    if entry.as_ref().map(Remembered::kept) != before {
        match entry {
            Some(remembered) => write(id, remembered),
            None => {
                if let Some(path) = file(id) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
    result
}

/// Remembers the `page` that plugin `id` has just published, and returns
/// the switches to tell it of: the ones changed while it was away that it
/// does not yet have that way. `heard` is whether the plugin can be told
/// now; until it can, they go on waiting.
pub(super) fn published(id: &str, page: &ExtensionPage, heard: bool) -> Vec<(String, bool)> {
    update(id, |entry| {
        let pending = entry.take().map(|earlier| earlier.pending).unwrap_or_default();
        let mut remembered = Remembered { page: page.clone(), pending };
        // What the plugin already has as it was left waits no longer. A
        // switch the page does not have may yet come: a plugin publishes
        // its page before its rows.
        remembered.pending.retain(|item, value| {
            !page
                .items
                .iter()
                .any(|row| matches!(row, PageItem::Switch { id, checked, .. } if id == item && checked == value))
        });
        let due = if heard { remembered.due(page) } else { Vec::new() };
        for (item, _) in &due {
            remembered.pending.remove(item);
        }
        *entry = Some(remembered);
        due
    })
}

/// The page plugin `id` last published, as it is to be shown while the
/// plugin is not running.
pub(super) fn page(id: &str) -> Option<ExtensionPage> {
    update(id, |entry| entry.as_ref().map(Remembered::shown))
}

/// Notes that the switch `item` of plugin `id`'s remembered page was set to
/// `value` while the plugin was away. `declared` is the page its manifest
/// declares, which is what is remembered of a plugin that has not run.
/// `false` if there is no such switch to remember it for.
pub(super) fn switched(id: &str, declared: Option<&ExtensionPage>, item: &str, value: bool) -> bool {
    update(id, |entry| match (entry.as_mut(), declared) {
        (Some(remembered), _) => remembered.switch(item, value),
        (None, Some(page)) => {
            let mut remembered = Remembered { page: page.clone(), pending: BTreeMap::new() };
            let known = remembered.switch(item, value);
            if known {
                *entry = Some(remembered);
            }
            known
        }
        (None, None) => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn switch(id: &str, checked: bool) -> PageItem {
        PageItem::Switch { id: id.into(), title: id.to_uppercase(), subtitle: String::new(), checked }
    }

    fn page(items: Vec<PageItem>) -> ExtensionPage {
        ExtensionPage { title: "Example".into(), description: "An example.".into(), items }
    }

    #[test]
    fn a_switch_changed_while_away_shows_changed_and_is_told_once() {
        let published = page(vec![
            PageItem::Section { title: "Options".into(), subtitle: String::new() },
            switch("a", false),
            switch("b", true),
            PageItem::Button { id: "go".into(), title: "Go".into(), subtitle: String::new(), label: "Go".into() },
        ]);
        let mut remembered = Remembered { page: published.clone(), pending: BTreeMap::new() };
        // A switch can be changed; a button, or a row that is not there, cannot.
        assert!(remembered.switch("a", true));
        assert!(!remembered.switch("go", true));
        assert!(!remembered.switch("missing", true));
        assert_eq!(remembered.shown().items[1], switch("a", true));
        assert_eq!(remembered.shown().items[2], switch("b", true));
        // The plugin is told of what it does not have that way.
        assert_eq!(remembered.due(&published), [("a".to_owned(), true)]);
        // Once it has it that way, or no longer has the switch, of nothing.
        assert!(remembered.due(&page(vec![switch("a", true), switch("b", true)])).is_empty());
        assert!(remembered.due(&page(vec![switch("b", true)])).is_empty());
        // Switched back before the plugin came, there is nothing to tell.
        assert!(remembered.switch("a", false));
        assert!(remembered.pending.is_empty());
    }

    #[test]
    fn a_page_survives_being_written_and_read() {
        let remembered = Remembered {
            page: page(vec![
                PageItem::Section { title: "Options".into(), subtitle: "What it does".into() },
                PageItem::Text { title: "A line".into(), subtitle: String::new() },
                switch("a", true),
                PageItem::Button { id: "go".into(), title: "Go".into(), subtitle: "Does it".into(), label: "Go".into() },
            ]),
            pending: BTreeMap::from([("a".to_owned(), false)]),
        };
        let text = serde_json::to_string(&remembered).unwrap();
        assert_eq!(serde_json::from_str::<Remembered>(&text).unwrap(), remembered);
        // What is written is the settings alone: no row of text, and no
        // line under a button, which say how things stood.
        let kept = remembered.kept();
        assert_eq!(
            kept.page.items,
            [
                PageItem::Section { title: "Options".into(), subtitle: "What it does".into() },
                switch("a", true),
                PageItem::Button { id: "go".into(), title: "Go".into(), subtitle: String::new(), label: "Go".into() },
            ]
        );
        assert_eq!(kept.pending, remembered.pending);
        // A manifest may leave out what has a usual value.
        let declared: ExtensionPage =
            serde_json::from_str(r#"{ "title": "Example", "items": [{ "kind": "switch", "id": "a", "title": "A" }] }"#).unwrap();
        assert_eq!(declared.items, [PageItem::Switch { id: "a".into(), title: "A".into(), subtitle: String::new(), checked: false }]);
        // Only a plain ID names a file.
        for id in ["", ".hidden", "a/b", "a\\b", "..", "a b"] {
            assert!(file(id).is_none(), "{id:?}");
        }
    }
}
