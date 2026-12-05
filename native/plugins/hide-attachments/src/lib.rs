//! HideAttachments: Equicord's HideMedia for Phoenix. Hide Media on a
//! message's menu draws it without its attachments and embeds, and Show
//! Media brings them back. Which messages is saved.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    clicked_message, id_field,
    render::{Change, message},
};
use std::{
    collections::HashSet,
    ffi::c_void,
    sync::{Arc, PoisonError, RwLock},
};

const NAMESPACE: &str = "hidden";
const KEY: &[u8] = b"media";
const HIDE: &str = "hide";
const SHOW: &str = "show";
/// The line drawn where the media was.
const HIDDEN: &str = "Media hidden";

const OPTIONS: &[Opt] = &[Opt::section("Hidden media", "Hide Media on a message's menu draws it without its attachments and embeds")];

/// The IDs as saved: each as eight little-endian bytes.
fn encode(ids: &HashSet<u64>) -> Vec<u8> {
    let mut sorted: Vec<u64> = ids.iter().copied().collect();
    sorted.sort_unstable();
    sorted.iter().flat_map(|id| id.to_le_bytes()).collect()
}

fn decode(bytes: &[u8]) -> HashSet<u64> {
    bytes.as_chunks::<8>().0.iter().copied().map(u64::from_le_bytes).collect()
}

/// The renderer's answer for the message described by `json`: one with
/// media to hide is drawn without it.
fn answer(hidden: &HashSet<u64>, json: &str) -> Option<String> {
    let message = message(json)?;
    let has_media = message.attachments > 0 || message.embeds > 0;
    if !has_media || !hidden.contains(&message.id) {
        return None;
    }
    Change { hide_media: true, accessories: vec![HIDDEN.into()], ..Change::default() }.answer()
}

struct Shared {
    host: Host,
    options: Options,
    hidden: RwLock<HashSet<u64>>,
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
            self.host.log(LogLevel::WARN, &format!("could not save which messages hide their media: {status}"));
        }
    }

    /// Hides `id`'s media, or with `hide` false shows it again.
    fn set(&self, id: u64, hide: bool) {
        let mut hidden = self.hidden.write().unwrap_or_else(PoisonError::into_inner);
        let changed = if hide { hidden.insert(id) } else { hidden.remove(&id) };
        drop(hidden);
        if changed {
            self.host.log(LogLevel::INFO, if hide { "hid a message's media" } else { "showed a message's media" });
            self.changed();
        }
    }

    fn show_all(&self) {
        self.hidden.write().unwrap_or_else(PoisonError::into_inner).clear();
        self.changed();
    }

    fn changed(&self) {
        self.save();
        if let Ok(render) = self.host.render() {
            let _ = render.refresh();
        }
        self.show();
    }

    /// The menu's items, Show Media only while some media is hidden, and
    /// the settings row that shows it all again.
    fn show(&self) {
        let count = self.hidden.read().unwrap_or_else(PoisonError::into_inner).len();
        let mut items = vec![MenuItem { menu: MENU_MESSAGE, id: HIDE, label: "Hide Media", flags: 0, icon: MENU_ICON_NONE }];
        if count > 0 {
            items.push(MenuItem { menu: MENU_MESSAGE, id: SHOW, label: "Show Media", flags: 0, icon: MENU_ICON_NONE });
        }
        if let Err(status) = self.host.menus().and_then(|menus| menus.set_items(&items)) {
            self.host.log(LogLevel::WARN, &format!("could not set the menu items: {status}"));
        }
        let row = match count {
            0 => Row::Text { title: "None hidden".into(), subtitle: String::new() },
            count => Row::Button {
                id: "show".into(),
                title: if count == 1 { "1 message without its media".into() } else { format!("{count} messages without their media") },
                subtitle: String::new(),
                label: "Show all".into(),
            },
        };
        let _ = self.options.set_extra(vec![row]);
    }

    fn setting(&self, id: &str, value: u8) {
        match id {
            "show" => self.show_all(),
            _ => {
                let _ = self.options.handle(id, value);
            }
        }
    }
}

fn clicked(shared: &Shared, click: &MenuClick<'_>) {
    let hide = match click.item {
        HIDE => true,
        SHOW => false,
        _ => return,
    };
    if let Some(id) = clicked_message(click.target).and_then(|message| id_field(&message, "id")) {
        shared.set(id, hide);
    }
}

struct HideAttachments {
    shared: Arc<Shared>,
}

impl Plugin for HideAttachments {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, hidden: RwLock::default() };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load();
        shared.options.publish("HideAttachments", "Hide a message's attachments and embeds.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let render = Arc::clone(shared);
        shared.host.render()?.set(move |shown| answer(&render.hidden.read().unwrap_or_else(PoisonError::into_inner), shown.json))?;
        let menu = Arc::clone(shared);
        shared.host.menus()?.set_handler(move |click| clicked(&menu, click))?;
        shared.show();
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.setting(id, value);
        }
    });
}

export_plugin! {
    type: HideAttachments,
    id: "protonncord.hide-attachments",
    name: "HideAttachments",
    version: "0.1.0",
    capabilities: ["menus", "render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(id: u64, attachments: usize, embeds: usize) -> String {
        format!(
            r#"{{"id":"{id}","channel_id":"2","author":{{"id":"3"}},"content":"x","attachments":{attachments},"embeds":{embeds}}}"#
        )
    }

    #[test]
    fn saved_ids_read_back() {
        let ids: HashSet<u64> = [1, 1_300_000_000_000_000_000].into();
        assert_eq!(decode(&encode(&ids)), ids);
    }

    #[test]
    fn only_marked_messages_with_media_lose_it() {
        let hidden: HashSet<u64> = [7].into();
        assert_eq!(answer(&hidden, &json(7, 1, 0)).as_deref(), Some(r#"{"accessories":["Media hidden"],"hide_media":true}"#));
        assert_eq!(answer(&hidden, &json(7, 0, 2)).as_deref(), Some(r#"{"accessories":["Media hidden"],"hide_media":true}"#));
        assert_eq!(answer(&hidden, &json(7, 0, 0)), None);
        assert_eq!(answer(&hidden, &json(8, 1, 1)), None);
    }
}
