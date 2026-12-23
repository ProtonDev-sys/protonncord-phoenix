//! StickerBlocker: Block Sticker on a message's menu blocks the message's
//! stickers, and unblocks those that are. A message with a blocked sticker
//! is drawn without it, with a line saying which. The plugin's page lists
//! them, each with Unblock.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_STICKER, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status,
    export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{
    clicked_message, id_field,
    render::{Change, Sticker, message},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    sync::{Arc, PoisonError, RwLock},
};

const NAMESPACE: &str = "blocked";
const KEY: &[u8] = b"stickers";
const BLOCK: &str = "block";
/// The settings button that unblocks one sticker: this and its ID.
const UNBLOCK_ONE: &str = "unblock:";
/// The most rows the page has room for.
const MOST_ROWS: usize = 200;

/// Blocked stickers by ID, with their names, as saved.
type Blocked = BTreeMap<u64, String>;

fn encode(blocked: &Blocked) -> Vec<u8> {
    let list: Vec<Value> =
        blocked.iter().map(|(id, name)| json!({ "id": id.to_string(), "name": name })).collect();
    Value::Array(list).to_string().into_bytes()
}

fn decode(bytes: &[u8]) -> Blocked {
    let Ok(Value::Array(list)) = serde_json::from_slice::<Value>(bytes) else { return Blocked::new() };
    list.iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?.parse().ok().filter(|id| *id != 0)?;
            Some((id, item["name"].as_str().unwrap_or_default().to_owned()))
        })
        .collect()
}

/// How a sticker is named in the line and on the page.
fn shown(name: &str) -> &str {
    if name.trim().is_empty() { "a sticker" } else { name }
}

/// The renderer's answer for a message with any blocked sticker: drawn
/// without its stickers, with a line naming the blocked ones.
fn answer(blocked: &Blocked, stickers: &[Sticker]) -> Option<String> {
    let names: Vec<&str> =
        stickers.iter().filter(|sticker| blocked.contains_key(&sticker.id)).map(|sticker| shown(&sticker.name)).collect();
    if names.is_empty() {
        return None;
    }
    let line = format!("Blocked sticker: {}", names.join(", "));
    Change { hide_stickers: true, accessories: vec![line], ..Change::default() }.answer()
}

/// The stickers of the message a menu was opened on, from the click's target.
fn clicked_stickers(target: &str) -> Vec<Sticker> {
    let Some(message) = clicked_message(target) else { return Vec::new() };
    let list = message.get("stickers").and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|sticker| {
            let name = sticker.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
            Some(Sticker { id: id_field(sticker, "id").filter(|&id| id != 0)?, name })
        })
        .collect()
}

/// Blocks `stickers`, or if any of them is blocked unblocks them. Returns
/// whether they are blocked now.
fn toggle(blocked: &mut Blocked, stickers: Vec<Sticker>) -> bool {
    let any = stickers.iter().any(|sticker| blocked.contains_key(&sticker.id));
    for sticker in stickers {
        if any {
            blocked.remove(&sticker.id);
        } else {
            blocked.insert(sticker.id, sticker.name);
        }
    }
    !any
}

struct Shared {
    host: Host,
    options: Options,
    blocked: RwLock<Blocked>,
}

impl Shared {
    fn load(&self) {
        if let Ok(Some(bytes)) = self.host.storage().and_then(|storage| storage.begin_read(NAMESPACE)?.get(KEY)) {
            *self.blocked.write().unwrap_or_else(PoisonError::into_inner) = decode(&bytes);
        }
    }

    fn save(&self) {
        let bytes = encode(&self.blocked.read().unwrap_or_else(PoisonError::into_inner));
        let saved = self.host.storage().and_then(|storage| {
            let mut write = storage.begin_write(NAMESPACE)?;
            write.put(KEY, &bytes)?;
            write.commit()
        });
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not save the blocked stickers: {status}"));
        }
    }

    fn render(&self, json: &str) -> Option<String> {
        let blocked = self.blocked.read().unwrap_or_else(PoisonError::into_inner);
        if blocked.is_empty() || json.contains(r#""stickers":[]"#) {
            return None;
        }
        answer(&blocked, &message(json)?.stickers)
    }

    fn clicked(&self, click: &MenuClick<'_>) {
        let stickers = clicked_stickers(click.target);
        if click.item != BLOCK || stickers.is_empty() {
            return;
        }
        let blocks = toggle(&mut self.blocked.write().unwrap_or_else(PoisonError::into_inner), stickers);
        self.host.log(LogLevel::INFO, if blocks { "blocked a sticker" } else { "unblocked a sticker" });
        self.changed();
    }

    fn unblock(&self, id: u64) {
        if self.blocked.write().unwrap_or_else(PoisonError::into_inner).remove(&id).is_some() {
            self.host.log(LogLevel::INFO, "unblocked a sticker");
            self.changed();
        }
    }

    fn changed(&self) {
        self.save();
        if let Ok(render) = self.host.render() {
            let _ = render.refresh();
        }
        self.show();
    }

    /// The menu's item, on messages with a sticker, and a row for each
    /// blocked one.
    fn show(&self) {
        let blocked = self.blocked.read().unwrap_or_else(PoisonError::into_inner).clone();
        // An item is the same on every message, so while some are blocked
        // it says both of what it does.
        let label = if blocked.is_empty() { "Block Sticker" } else { "Block or Unblock Sticker" };
        let item = MenuItem { menu: MENU_MESSAGE, id: BLOCK, label, flags: MENU_ITEM_NEEDS_STICKER, icon: MENU_ICON_NONE };
        if let Err(status) = self.host.menus().and_then(|menus| menus.set_items(&[item])) {
            self.host.log(LogLevel::WARN, &format!("could not set the menu item: {status}"));
        }
        let row = |(id, name): (&u64, &String)| Row::Button {
            id: format!("{UNBLOCK_ONE}{id}"),
            title: shown(name).to_owned(),
            subtitle: String::new(),
            label: "Unblock".into(),
        };
        let _ = self.options.set_extra(blocked.iter().take(MOST_ROWS).map(row).collect());
    }

    fn setting(&self, id: &str) {
        if let Some(sticker) = id.strip_prefix(UNBLOCK_ONE).and_then(|id| id.parse().ok()) {
            self.unblock(sticker);
        }
    }
}

struct StickerBlocker {
    shared: Arc<Shared>,
}

impl Plugin for StickerBlocker {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, &[])?, blocked: RwLock::default() };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load();
        shared.options.publish("StickerBlocker", "Right-click a message with a sticker to block the sticker.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let render = Arc::clone(shared);
        shared.host.render()?.set(move |shown| render.render(shown.json))?;
        let menu = Arc::clone(shared);
        shared.host.menus()?.set_handler(move |click| menu.clicked(click))?;
        shared.show();
        Ok(())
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
    type: StickerBlocker,
    id: "protonncord.sticker-blocker",
    name: "StickerBlocker",
    version: "0.1.0",
    capabilities: ["menus", "render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sticker(id: u64, name: &str) -> Sticker {
        Sticker { id, name: name.into() }
    }

    #[test]
    fn saved_stickers_read_back() {
        let blocked: Blocked = [(749_054_660_769_218_631, "Wave".to_owned()), (2, String::new())].into();
        assert_eq!(decode(&encode(&blocked)), blocked);
        assert!(decode(b"not json").is_empty());
    }

    #[test]
    fn only_messages_with_a_blocked_sticker_lose_them() {
        let blocked: Blocked = [(7, "Wave".to_owned()), (8, String::new())].into();
        assert_eq!(
            answer(&blocked, &[sticker(7, "Wave")]).as_deref(),
            Some(r#"{"accessories":["Blocked sticker: Wave"],"hide_stickers":true}"#)
        );
        assert_eq!(
            answer(&blocked, &[sticker(8, ""), sticker(9, "Hi")]).as_deref(),
            Some(r#"{"accessories":["Blocked sticker: a sticker"],"hide_stickers":true}"#)
        );
        assert_eq!(answer(&blocked, &[sticker(9, "Hi")]), None);
        assert_eq!(answer(&blocked, &[]), None);
    }

    #[test]
    fn the_clicked_message_gives_its_stickers() {
        let target = r#"{"message":{"id":"5","stickers":[{"id":"7","name":"Wave"},{"id":"8"},{"name":"none"},null]}}"#;
        assert_eq!(clicked_stickers(target), [sticker(7, "Wave"), sticker(8, "")]);
        assert!(clicked_stickers(r#"{"message":{"id":"5"}}"#).is_empty());
        assert!(clicked_stickers("not json").is_empty());
    }

    #[test]
    fn the_item_blocks_and_unblocks() {
        let mut blocked = Blocked::new();
        assert!(toggle(&mut blocked, vec![sticker(7, "Wave"), sticker(8, "Hi")]));
        assert_eq!(blocked.len(), 2);
        // One of a message's two is enough for its item to unblock.
        assert!(!toggle(&mut blocked, vec![sticker(8, "Hi"), sticker(9, "New")]));
        assert_eq!(blocked.keys().copied().collect::<Vec<_>>(), [7]);
    }
}
