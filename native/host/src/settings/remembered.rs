//! What each plugin's settings page last held.
//!
//! A plugin publishes its page while it runs. Kept here, the page is the
//! same when the plugin is off, starting or being reloaded: its rows stay
//! where they were, and everything it sets can be changed. What was
//! changed while the plugin was not there to hear of it waits here and is
//! handed to the plugin when it next publishes its page.
//!
//! Pages are kept in `data\.pages\<plugin id>.json`, beside the plugins'
//! own folders and out of every plugin's reach. Only what is a setting is
//! written there: headings, switches and what each button is. A row of
//! text, the line under a button and a switch's tag say how things stand
//! just now (a conversation's name, a key's fingerprint), and are kept only
//! until Discord closes.
//!
//! A plugin that has never run has no page here. Its manifest may declare
//! one, which is shown instead and becomes the remembered page the first
//! time something on it is changed.

use super::{ExtensionPage, Look, PageItem};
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
    /// Choices made while the plugin was away, by row ID: the place of the
    /// option chosen.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chosen: BTreeMap<String, u8>,
    /// What fields were given while the plugin was away, by row ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    typed: BTreeMap<String, String>,
}

/// What a plugin is told a row was set to while it was away.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Due {
    Value(u8),
    Text(String),
}

impl Remembered {
    fn of(page: ExtensionPage) -> Self {
        Self { page, pending: BTreeMap::new(), chosen: BTreeMap::new(), typed: BTreeMap::new() }
    }

    /// What of it is written to disk: the settings, without what the page
    /// said of how things stood.
    fn kept(&self) -> Self {
        let items = self
            .page
            .items
            .iter()
            .enumerate()
            .filter_map(|(at, item)| match item {
                // The rows folded under a line of text need it to open them.
                PageItem::Text { title, look, .. } if self.page.items.get(at + 1).is_some_and(PageItem::is_under) && !look.under => {
                    Some(PageItem::Text { title: title.clone(), subtitle: String::new(), look: Look::default() })
                }
                PageItem::Text { .. } => None,
                PageItem::Button { id, title, label, look, .. } => {
                    Some(PageItem::Button { id: id.clone(), title: title.clone(), subtitle: String::new(), label: label.clone(), look: look.clone() })
                }
                PageItem::Switch { id, title, subtitle, checked, look } => Some(PageItem::Switch {
                    id: id.clone(),
                    title: title.clone(),
                    subtitle: subtitle.clone(),
                    checked: *checked,
                    // Its tag says how things stand just now.
                    look: Look { tag: String::new(), ..look.clone() },
                }),
                other => Some(other.clone()),
            })
            .collect();
        Self { page: ExtensionPage { items, ..self.page.clone() }, ..self.clone() }
    }

    /// The page as it is to be shown: with what was switched, chosen and
    /// typed since.
    fn shown(&self) -> ExtensionPage {
        let mut page = self.page.clone();
        for item in &mut page.items {
            match item {
                PageItem::Switch { id, checked, .. } => {
                    if let Some(&value) = self.pending.get(id) {
                        *checked = value;
                    }
                }
                PageItem::Choice { id, options, chosen, subtitle, .. } => {
                    if let Some(&index) = self.chosen.get(id).filter(|&&index| usize::from(index) < options.len()) {
                        *chosen = usize::from(index);
                        // The line under it was about the option it had.
                        subtitle.clear();
                    }
                }
                PageItem::Input { id, value, .. } => {
                    if let Some(text) = self.typed.get(id) {
                        value.clone_from(text);
                    }
                }
                _ => {}
            }
        }
        page
    }

    /// Notes that option `index` of the choice `item` was chosen. `false`
    /// if the page has no such choice, or the choice no such option.
    fn choose(&mut self, item: &str, index: u8) -> bool {
        let Some(published) = self.page.items.iter().find_map(|row| match row {
            PageItem::Choice { id, options, chosen, .. } if id == item && usize::from(index) < options.len() => Some(*chosen),
            _ => None,
        }) else {
            return false;
        };
        // Back as the plugin has it, there is nothing to tell it.
        if published == usize::from(index) {
            self.chosen.remove(item);
        } else {
            self.chosen.insert(item.to_owned(), index);
        }
        true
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

    /// Notes that the field `item` was given `text`. `false` if the page has
    /// no such field, or it is a secret, which is never kept.
    fn write(&mut self, item: &str, text: &str) -> bool {
        let Some(published) = self.page.items.iter().find_map(|row| match row {
            PageItem::Input { id, value, secret: false, .. } if id == item => Some(value),
            _ => None,
        }) else {
            return false;
        };
        // Back as the plugin has it, there is nothing to tell it.
        if published == text {
            self.typed.remove(item);
        } else {
            self.typed.insert(item.to_owned(), text.to_owned());
        }
        true
    }

    /// What is still to be told to a plugin that has just published `page`:
    /// the rows that are not yet as they were left.
    fn due(&self, page: &ExtensionPage) -> Vec<(String, Due)> {
        let switches = self
            .pending
            .iter()
            .filter(|&(item, &value)| {
                page.items.iter().any(
                    |row| matches!(row, PageItem::Switch { id, checked, .. } if id == item && *checked != value),
                )
            })
            .map(|(item, &value)| (item.clone(), Due::Value(u8::from(value))));
        let choices = self
            .chosen
            .iter()
            .filter(|&(item, &index)| {
                page.items.iter().any(|row| {
                    matches!(row, PageItem::Choice { id, options, chosen, .. }
                        if id == item && *chosen != usize::from(index) && usize::from(index) < options.len())
                })
            })
            .map(|(item, &index)| (item.clone(), Due::Value(index)));
        let fields = self
            .typed
            .iter()
            .filter(|&(item, text)| {
                page.items.iter().any(|row| matches!(row, PageItem::Input { id, value, secret: false, .. } if id == item && value != text))
            })
            .map(|(item, text)| (item.clone(), Due::Text(text.clone())));
        switches.chain(choices).chain(fields).collect()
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
/// the rows to tell it of: the ones changed while it was away that it does
/// not yet have that way. `heard` is whether the plugin
/// can be told now; until it can, they go on waiting.
pub(super) fn published(id: &str, page: &ExtensionPage, heard: bool) -> Vec<(String, Due)> {
    update(id, |entry| {
        let mut remembered = match entry.take() {
            Some(earlier) => Remembered { page: page.clone(), ..earlier },
            None => Remembered::of(page.clone()),
        };
        // What the plugin already has as it was left waits no longer. A
        // switch the page does not have may yet come: a plugin publishes
        // its page before its rows.
        remembered.pending.retain(|item, value| {
            !page
                .items
                .iter()
                .any(|row| matches!(row, PageItem::Switch { id, checked, .. } if id == item && checked == value))
        });
        remembered.chosen.retain(|item, index| {
            !page
                .items
                .iter()
                .any(|row| matches!(row, PageItem::Choice { id, chosen, .. } if id == item && *chosen == usize::from(*index)))
        });
        remembered.typed.retain(|item, text| {
            !page.items.iter().any(|row| matches!(row, PageItem::Input { id, value, .. } if id == item && value == text))
        });
        let due = if heard { remembered.due(page) } else { Vec::new() };
        for (item, _) in &due {
            remembered.pending.remove(item);
            remembered.chosen.remove(item);
            remembered.typed.remove(item);
        }
        *entry = Some(remembered);
        due
    })
}

/// The page plugin `id` last published, as it is to be shown while the
/// plugin is not running.
pub(super) fn page(id: &str) -> Option<ExtensionPage> {
    let mut pages = PAGES.lock().unwrap_or_else(PoisonError::into_inner);
    pages.entry(id.to_owned()).or_insert_with(|| read(id)).as_ref().map(Remembered::shown)
}

/// Makes `change` to what is remembered of plugin `id`'s page while the
/// plugin is away. `declared` is the page its manifest declares, which is
/// what is remembered of a plugin that has not run. `false` if the page
/// has no row the change is for.
fn changed(id: &str, declared: Option<&ExtensionPage>, change: impl Fn(&mut Remembered) -> bool) -> bool {
    update(id, |entry| match (entry.as_mut(), declared) {
        (Some(remembered), _) => change(remembered),
        (None, Some(page)) => {
            let mut remembered = Remembered::of(page.clone());
            let known = change(&mut remembered);
            if known {
                *entry = Some(remembered);
            }
            known
        }
        (None, None) => false,
    })
}

/// Notes that the switch `item` of plugin `id`'s remembered page was set to
/// `value` while the plugin was away. `false` if there is no such switch
/// to remember it for.
pub(super) fn switched(id: &str, declared: Option<&ExtensionPage>, item: &str, value: bool) -> bool {
    changed(id, declared, |remembered| remembered.switch(item, value))
}

/// Notes that option `index` of the choice `item` of plugin `id`'s
/// remembered page was chosen while the plugin was away. `false` if there
/// is no such choice, or it has no such option.
pub(super) fn chose(id: &str, declared: Option<&ExtensionPage>, item: &str, index: u8) -> bool {
    changed(id, declared, |remembered| remembered.choose(item, index))
}

/// Notes that the field `item` of plugin `id`'s remembered page was given
/// `text` while the plugin was away. `false` if there is no such field, or
/// it is a secret.
pub(super) fn wrote(id: &str, declared: Option<&ExtensionPage>, item: &str, text: &str) -> bool {
    changed(id, declared, |remembered| remembered.write(item, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn switch(id: &str, checked: bool) -> PageItem {
        PageItem::Switch { id: id.into(), title: id.to_uppercase(), subtitle: String::new(), checked, look: Look::default() }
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
            PageItem::Button { id: "go".into(), title: "Go".into(), subtitle: String::new(), label: "Go".into(), look: Look::default() },
        ]);
        let mut remembered = Remembered::of(published.clone());
        // A switch can be changed; a button, or a row that is not there, cannot.
        assert!(remembered.switch("a", true));
        assert!(!remembered.switch("go", true));
        assert!(!remembered.switch("missing", true));
        assert_eq!(remembered.shown().items[1], switch("a", true));
        assert_eq!(remembered.shown().items[2], switch("b", true));
        // The plugin is told of what it does not have that way.
        assert_eq!(remembered.due(&published), [("a".to_owned(), Due::Value(1))]);
        // Once it has it that way, or no longer has the switch, of nothing.
        assert!(remembered.due(&page(vec![switch("a", true), switch("b", true)])).is_empty());
        assert!(remembered.due(&page(vec![switch("b", true)])).is_empty());
        // Switched back before the plugin came, there is nothing to tell.
        assert!(remembered.switch("a", false));
        assert!(remembered.pending.is_empty());
    }

    #[test]
    fn a_choice_made_while_away_shows_chosen_and_is_told_once() {
        let choice = |chosen: usize| PageItem::Choice {
            id: "tone".into(),
            title: "Tone".into(),
            subtitle: String::new(),
            options: vec!["Low".into(), "Middle".into(), "High".into()],
            chosen,
            look: Look::default(),
        };
        let published = page(vec![switch("a", false), choice(0)]);
        let mut remembered = Remembered::of(published.clone());
        // An option the choice has can be chosen; nothing else can.
        assert!(remembered.choose("tone", 2));
        assert!(!remembered.choose("tone", 3));
        assert!(!remembered.choose("a", 1));
        assert!(!remembered.choose("missing", 0));
        assert_eq!(remembered.shown().items[1], choice(2));
        assert_eq!(remembered.due(&published), [("tone".to_owned(), Due::Value(2))]);
        // With a switch waiting too, both are told, each with its value.
        assert!(remembered.switch("a", true));
        assert_eq!(remembered.due(&published), [("a".to_owned(), Due::Value(1)), ("tone".to_owned(), Due::Value(2))]);
        // It is written and read back with the rest.
        let text = serde_json::to_string(&remembered).unwrap();
        assert_eq!(serde_json::from_str::<Remembered>(&text).unwrap(), remembered);
        // A plugin that comes back with fewer options is not told of one it does not have.
        let fewer = page(vec![PageItem::Choice { id: "tone".into(), title: "Tone".into(), subtitle: String::new(), options: vec!["Low".into()], chosen: 0, look: Look::default() }]);
        assert!(remembered.due(&fewer).is_empty());
        let mut shown = Remembered { chosen: remembered.chosen.clone(), ..Remembered::of(fewer) }.shown();
        assert!(matches!(shown.items.remove(0), PageItem::Choice { chosen: 0, .. }));
        // Chosen back before the plugin came, there is nothing to tell.
        assert!(remembered.choose("tone", 0));
        assert!(remembered.chosen.is_empty());
    }

    #[test]
    fn a_field_filled_in_while_away_shows_its_text_and_is_told_once() {
        let field = |id: &str, value: &str, secret: bool| PageItem::Input {
            id: id.into(),
            title: id.to_uppercase(),
            subtitle: String::new(),
            value: value.into(),
            secret,
            look: Look::default(),
        };
        let published = page(vec![switch("a", false), field("words", "", false), field("key", "", true)]);
        let mut remembered = Remembered::of(published.clone());
        assert!(remembered.write("words", "tea, cake"));
        // A secret is never kept, and only a field takes text.
        assert!(!remembered.write("key", "hunter2"));
        assert!(!remembered.write("a", "yes"));
        assert!(!remembered.write("missing", "yes"));
        assert_eq!(remembered.shown().items[1], field("words", "tea, cake", false));
        assert_eq!(remembered.due(&published), [("words".to_owned(), Due::Text("tea, cake".into()))]);
        // It is written and read back with the rest.
        let text = serde_json::to_string(&remembered.kept()).unwrap();
        assert!(!text.contains("hunter2"));
        assert_eq!(serde_json::from_str::<Remembered>(&text).unwrap().typed, remembered.typed);
        // The plugin has it already, or has no such field: nothing to tell.
        assert!(remembered.due(&page(vec![field("words", "tea, cake", false)])).is_empty());
        assert!(remembered.due(&page(vec![switch("a", false)])).is_empty());
        assert!(remembered.write("words", ""));
        assert!(remembered.typed.is_empty());
    }

    #[test]
    fn a_page_survives_being_written_and_read() {
        let under = Look { under: true, ..Look::default() };
        let remembered = Remembered {
            page: page(vec![
                PageItem::Section { title: "Options".into(), subtitle: "What it does".into() },
                PageItem::Text { title: "A line".into(), subtitle: String::new(), look: Look::default() },
                PageItem::Switch {
                    id: "a".into(),
                    title: "A".into(),
                    subtitle: String::new(),
                    checked: true,
                    look: Look { tag: "Running".into(), ..Look::default() },
                },
                PageItem::Button { id: "go".into(), title: "Go".into(), subtitle: "Does it".into(), label: "Go".into(), look: under.clone() },
                PageItem::Text { title: "More".into(), subtitle: "2 of them".into(), look: Look::default() },
                PageItem::Text { title: "How it stands".into(), subtitle: String::new(), look: under.clone() },
                PageItem::Button { id: "add".into(), title: "Add".into(), subtitle: String::new(), label: "Add".into(), look: under.clone() },
            ]),
            pending: BTreeMap::from([("a".to_owned(), false)]),
            chosen: BTreeMap::new(),
            typed: BTreeMap::new(),
        };
        let text = serde_json::to_string(&remembered).unwrap();
        assert_eq!(serde_json::from_str::<Remembered>(&text).unwrap(), remembered);
        // What is written is the settings alone: no tag, no line under a
        // button and no row of text, which say how things stood, but for
        // the title of one that opens rows.
        let kept = remembered.kept();
        assert_eq!(
            kept.page.items,
            [
                PageItem::Section { title: "Options".into(), subtitle: "What it does".into() },
                switch("a", true),
                PageItem::Button { id: "go".into(), title: "Go".into(), subtitle: String::new(), label: "Go".into(), look: under.clone() },
                PageItem::Text { title: "More".into(), subtitle: String::new(), look: Look::default() },
                PageItem::Button { id: "add".into(), title: "Add".into(), subtitle: String::new(), label: "Add".into(), look: under },
            ]
        );
        assert_eq!(kept.pending, remembered.pending);
        // A manifest may leave out what has a usual value.
        let declared: ExtensionPage =
            serde_json::from_str(r#"{ "title": "Example", "items": [{ "kind": "switch", "id": "a", "title": "A" }] }"#).unwrap();
        assert_eq!(
            declared.items,
            [PageItem::Switch { id: "a".into(), title: "A".into(), subtitle: String::new(), checked: false, look: Look::default() }]
        );
        // Only a plain ID names a file.
        for id in ["", ".hidden", "a/b", "a\\b", "..", "a b"] {
            assert!(file(id).is_none(), "{id:?}");
        }
    }
}
