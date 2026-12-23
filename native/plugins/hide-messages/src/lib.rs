//! HideMessages: Equicord's plugin of the same name for Phoenix. Hide
//! Message on a message's menu takes it out of chat until the settings page
//! shows it again. Which messages is saved; who wrote them and what they
//! say is only known while Phoenix runs, from the menu or once they would
//! have been drawn.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{
    clicked_message, clock, id_field, one_line,
    render::{Change, message},
    snowflake_millis, user_name,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

const NAMESPACE: &str = "hidden";
const KEY: &[u8] = b"messages";
const ITEM: &str = "hide";
const SHOW_ALL: &str = "show";
/// The settings button that shows one message again: this and its ID.
const SHOW_ONE: &str = "show:";
/// The most messages the page lists, the newest of them.
const MOST_ROWS: usize = 20;

/// The IDs as saved: each as eight little-endian bytes.
fn encode(ids: &HashSet<u64>) -> Vec<u8> {
    let mut sorted: Vec<u64> = ids.iter().copied().collect();
    sorted.sort_unstable();
    sorted.iter().flat_map(|id| id.to_le_bytes()).collect()
}

fn decode(bytes: &[u8]) -> HashSet<u64> {
    bytes.as_chunks::<8>().0.iter().copied().map(u64::from_le_bytes).collect()
}

/// Who wrote a hidden message, and the start of what it says.
type Note = (String, String);

/// A row of the page for each of the newest of `hidden`, and over them a
/// button for all.
fn rows(hidden: &HashSet<u64>, notes: &HashMap<u64, Note>, now: u64) -> Vec<Row> {
    let button = |id: String, title: String, subtitle: String, label: &str| Row::Button { id, title, subtitle, label: label.to_owned() };
    let mut newest: Vec<u64> = hidden.iter().copied().collect();
    newest.sort_unstable_by(|a, b| b.cmp(a));
    let mut rows = Vec::new();
    if newest.len() > 1 {
        rows.push(button(SHOW_ALL.to_owned(), format!("{} messages hidden", newest.len()), String::new(), "Show all"));
    }
    rows.extend(newest.into_iter().take(MOST_ROWS).map(|id| {
        let sent = clock::when(snowflake_millis(id), now);
        let (title, subtitle) = match notes.get(&id) {
            Some((author, text)) => (author.clone(), format!("{sent}: {text}")),
            None => ("A message".to_owned(), sent),
        };
        button(format!("{SHOW_ONE}{id}"), title, subtitle, "Show")
    }));
    rows
}

fn note(author: &str, content: &str) -> Note {
    (one_line(author, 60), one_line(content, 80))
}

struct Shared {
    host: Host,
    options: Options,
    hidden: RwLock<HashSet<u64>>,
    /// Of hidden messages only.
    notes: Mutex<HashMap<u64, Note>>,
}

impl Shared {
    fn load(&self) {
        if let Ok(Some(bytes)) = self.host.storage().and_then(|storage| storage.begin_read(NAMESPACE)?.get(KEY)) {
            *self.hidden.write().unwrap_or_else(PoisonError::into_inner) = decode(&bytes);
        }
    }

    fn save(&self) {
        let bytes = encode(&self.hidden.read().unwrap_or_else(PoisonError::into_inner));
        let saved = self.host.storage().and_then(|storage| {
            let mut write = storage.begin_write(NAMESPACE)?;
            write.put(KEY, &bytes)?;
            write.commit()
        });
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not save the hidden messages: {status}"));
        }
    }

    /// The renderer's answer for the message `id`, described by `json`.
    fn render(&self, id: u64, json: &str) -> Option<String> {
        if !self.hidden.read().unwrap_or_else(PoisonError::into_inner).contains(&id) {
            return None;
        }
        // Hidden before Phoenix last started: the page can say what it is
        // from now on.
        let known = self.notes.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&id);
        if !known && let Some(message) = message(json) {
            self.notes.lock().unwrap_or_else(PoisonError::into_inner).insert(id, note(message.author.shown_name(), &message.content));
            self.show();
        }
        Change::hide().answer()
    }

    fn changed(&self) {
        self.save();
        if let Ok(render) = self.host.render() {
            let _ = render.refresh();
        }
        self.show();
    }

    fn clicked(&self, click: &MenuClick<'_>) {
        let Some(message) = clicked_message(click.target).filter(|_| click.item == ITEM) else { return };
        let Some(id) = id_field(&message, "id") else { return };
        if let Some(author) = message.get("author").and_then(user_name) {
            let content = message.get("content").and_then(|content| content.as_str()).unwrap_or_default();
            self.notes.lock().unwrap_or_else(PoisonError::into_inner).insert(id, note(author, content));
        }
        if self.hidden.write().unwrap_or_else(PoisonError::into_inner).insert(id) {
            self.host.log(LogLevel::INFO, "hid a message");
            self.changed();
        }
    }

    /// Lists the hidden messages on the page.
    fn show(&self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64);
        let rows = rows(
            &self.hidden.read().unwrap_or_else(PoisonError::into_inner),
            &self.notes.lock().unwrap_or_else(PoisonError::into_inner),
            now,
        );
        let _ = self.options.set_extra(rows);
    }

    fn setting(&self, id: &str) {
        if id == SHOW_ALL {
            self.hidden.write().unwrap_or_else(PoisonError::into_inner).clear();
            self.notes.lock().unwrap_or_else(PoisonError::into_inner).clear();
        } else if let Some(id) = id.strip_prefix(SHOW_ONE).and_then(|id| id.parse().ok()) {
            self.hidden.write().unwrap_or_else(PoisonError::into_inner).remove(&id);
            self.notes.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        } else {
            return;
        }
        self.changed();
    }
}

struct HideMessages {
    shared: Arc<Shared>,
}

impl Plugin for HideMessages {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, &[])?, hidden: RwLock::default(), notes: Mutex::default() };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load();
        shared.options.publish("HideMessages", "Right-click a message to hide it.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let render = Arc::clone(shared);
        shared.host.render()?.set(move |shown| render.render(shown.message, shown.json))?;
        let menu = Arc::clone(shared);
        let menus = shared.host.menus()?;
        menus.set_handler(move |click| menu.clicked(click))?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: ITEM, label: "Hide Message", flags: 0, icon: MENU_ICON_NONE }])
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, _value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.setting(id);
        }
    });
}

export_plugin! {
    type: HideMessages,
    id: "protonncord.hide-messages",
    name: "HideMessages",
    version: "0.1.0",
    capabilities: ["menus", "render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_ids_read_back() {
        let ids: HashSet<u64> = [1, 1_300_000_000_000_000_000, u64::MAX].into();
        assert_eq!(decode(&encode(&ids)), ids);
        assert!(decode(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn the_page_lists_the_newest_and_a_button_for_all() {
        let known = |rows: &[Row]| {
            rows.iter()
                .map(|row| match row {
                    Row::Button { id, title, label, .. } => (id.clone(), title.clone(), label.clone()),
                    _ => panic!("a button"),
                })
                .collect::<Vec<_>>()
        };
        let notes: HashMap<u64, Note> = [(9 << 22, note("Some One", "hi\nthere"))].into();
        assert!(rows(&HashSet::new(), &notes, 0).is_empty());
        let one = rows(&[9 << 22].into(), &notes, 0);
        assert_eq!(known(&one), [(format!("show:{}", 9u64 << 22), "Some One".into(), "Show".into())]);
        assert!(matches!(&one[0], Row::Button { subtitle, .. } if subtitle.ends_with(": hi there")));
        let two = known(&rows(&[8 << 22, 9 << 22].into(), &notes, 0));
        assert_eq!((two[0].1.as_str(), two[1].1.as_str(), two[2].1.as_str()), ("2 messages hidden", "Some One", "A message"));
        let many: HashSet<u64> = (1..100).map(|id| id << 22).collect();
        assert_eq!(rows(&many, &notes, 0).len(), MOST_ROWS + 1);
    }
}
