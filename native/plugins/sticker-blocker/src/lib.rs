//! StickerBlocker: Block Sticker on a message's menu blocks the message's
//! stickers. A message with a blocked sticker is drawn without it, with a
//! line saying which. The plugin's page lists them, each with Unblock.

use protoncord_phoenix_api::{
    Host, INVALID_ARGUMENT, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_STICKER, MENU_MESSAGE, MenuClick, MenuItem, PcStr,
    Plugin, Status, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::{
    clicked_message, id_field,
    render::{Change, Sticker, message},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError, RwLock},
};

const NAMESPACE: &str = "blocked";
const KEY: &[u8] = b"stickers";
const BLOCK: &str = "block";
const UNBLOCK: &str = "unblock";
/// The settings button that unblocks one sticker: this and its ID.
const UNBLOCK_ONE: &str = "unblock:";
/// Messages whose stickers are remembered for the menu.
const REMEMBERED: usize = 2048;

const OPTIONS: &[Opt] =
    &[Opt::section("Blocked stickers", "Block Sticker on a message's menu draws messages without that sticker")];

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

/// The stickers of messages drawn lately, for the menu, which is not told
/// them.
#[derive(Default)]
struct Seen {
    stickers: HashMap<u64, Vec<Sticker>>,
    order: VecDeque<u64>,
}

impl Seen {
    fn remember(&mut self, message: u64, stickers: &[Sticker]) {
        if self.stickers.insert(message, stickers.to_vec()).is_none() {
            self.order.push_back(message);
            if self.order.len() > REMEMBERED
                && let Some(oldest) = self.order.pop_front()
            {
                self.stickers.remove(&oldest);
            }
        }
    }
}

struct Shared {
    host: Host,
    options: Options,
    blocked: RwLock<Blocked>,
    seen: Mutex<Seen>,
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
        let message = message(json)?;
        if message.stickers.is_empty() {
            return None;
        }
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).remember(message.id, &message.stickers);
        answer(&self.blocked.read().unwrap_or_else(PoisonError::into_inner), &message.stickers)
    }

    /// Blocks the stickers of message `id`, or with `block` false unblocks
    /// them.
    fn set_message(&self, id: u64, block: bool) {
        let stickers = self.seen.lock().unwrap_or_else(PoisonError::into_inner).stickers.get(&id).cloned();
        let Some(stickers) = stickers else {
            self.host.log(LogLevel::INFO, "that message has no sticker");
            return;
        };
        let mut blocked = self.blocked.write().unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        for sticker in stickers {
            changed |= if block {
                blocked.insert(sticker.id, sticker.name).is_none()
            } else {
                blocked.remove(&sticker.id).is_some()
            };
        }
        drop(blocked);
        if changed {
            self.host.log(LogLevel::INFO, if block { "blocked a sticker" } else { "unblocked a sticker" });
            self.changed();
        }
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

    /// The menu's items, Unblock Sticker only while some are blocked, and a
    /// row for each blocked sticker.
    fn show(&self) {
        let blocked = self.blocked.read().unwrap_or_else(PoisonError::into_inner).clone();
        let set = |flags| self.host.menus().and_then(|menus| menus.set_items(&items(!blocked.is_empty(), flags)));
        // A host older than the sticker flag refuses it; there the items
        // show on every message.
        let set = match set(MENU_ITEM_NEEDS_STICKER) {
            Err(INVALID_ARGUMENT) => set(0),
            set => set,
        };
        if let Err(status) = set {
            self.host.log(LogLevel::WARN, &format!("could not set the menu items: {status}"));
        }
        let rows = if blocked.is_empty() {
            vec![Row::Text { title: "None blocked".into(), subtitle: String::new() }]
        } else {
            blocked
                .iter()
                .map(|(id, name)| Row::Button {
                    id: format!("{UNBLOCK_ONE}{id}"),
                    title: shown(name).to_owned(),
                    subtitle: id.to_string(),
                    label: "Unblock".into(),
                })
                .collect()
        };
        let _ = self.options.set_extra(rows);
    }

    fn setting(&self, id: &str, value: u8) {
        match id.strip_prefix(UNBLOCK_ONE).and_then(|id| id.parse().ok()) {
            Some(sticker) => self.unblock(sticker),
            None => {
                let _ = self.options.handle(id, value);
            }
        }
    }
}

/// Block Sticker, and Unblock Sticker while some are blocked, each only on
/// messages with a sticker where the host can tell.
fn items(any_blocked: bool, flags: u32) -> Vec<MenuItem<'static>> {
    let item = |id, label| MenuItem { menu: MENU_MESSAGE, id, label, flags, icon: MENU_ICON_NONE };
    let mut items = vec![item(BLOCK, "Block Sticker")];
    if any_blocked {
        items.push(item(UNBLOCK, "Unblock Sticker"));
    }
    items
}

fn clicked(shared: &Shared, click: &MenuClick<'_>) {
    let block = match click.item {
        BLOCK => true,
        UNBLOCK => false,
        _ => return,
    };
    if let Some(id) = clicked_message(click.target).and_then(|message| id_field(&message, "id")) {
        shared.set_message(id, block);
    }
}

struct StickerBlocker {
    shared: Arc<Shared>,
}

impl Plugin for StickerBlocker {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared {
            host,
            options: Options::load(host, OPTIONS)?,
            blocked: RwLock::default(),
            seen: Mutex::default(),
        };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load();
        shared.options.publish("StickerBlocker", "Block stickers you do not want to see.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let render = Arc::clone(shared);
        shared.host.render()?.set(move |shown| render.render(shown.json))?;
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
    fn the_items_need_a_sticker_and_unblock_needs_a_blocked_one() {
        let ids = |items: Vec<MenuItem<'static>>| items.into_iter().map(|item| (item.id, item.flags)).collect::<Vec<_>>();
        assert_eq!(ids(items(false, MENU_ITEM_NEEDS_STICKER)), [(BLOCK, MENU_ITEM_NEEDS_STICKER)]);
        assert_eq!(ids(items(true, 0)), [(BLOCK, 0), (UNBLOCK, 0)]);
    }

    #[test]
    fn the_menu_remembers_recent_messages_only() {
        let mut seen = Seen::default();
        for message in 0..(REMEMBERED as u64 + 10) {
            seen.remember(message, &[sticker(1, "a")]);
        }
        assert_eq!(seen.stickers.len(), REMEMBERED);
        assert!(!seen.stickers.contains_key(&0));
        assert!(seen.stickers.contains_key(&(REMEMBERED as u64 + 9)));
    }
}
