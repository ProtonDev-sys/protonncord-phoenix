//! HideMessages: Equicord's plugin of the same name for Phoenix. Hide
//! Message on a message's menu takes it out of chat until Phoenix restarts,
//! or for good with Keep hidden on. The settings page shows them again.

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
const KEY: &[u8] = b"messages";
const ITEM: &str = "hide";

const OPTIONS: &[Opt] = &[
    Opt::section("Hidden messages", "Hide Message on a message's menu takes it out of chat"),
    Opt::switch("keep", "Keep hidden", "Still hidden after Phoenix restarts", false),
];

/// The IDs as saved: each as eight little-endian bytes.
fn encode(ids: &HashSet<u64>) -> Vec<u8> {
    let mut sorted: Vec<u64> = ids.iter().copied().collect();
    sorted.sort_unstable();
    sorted.iter().flat_map(|id| id.to_le_bytes()).collect()
}

fn decode(bytes: &[u8]) -> HashSet<u64> {
    bytes.as_chunks::<8>().0.iter().copied().map(u64::from_le_bytes).collect()
}

/// The renderer's answer for the message described by `json`.
fn answer(hidden: &HashSet<u64>, json: &str) -> Option<String> {
    let message = message(json)?;
    if hidden.contains(&message.id) { Change::hide().answer() } else { None }
}

struct Shared {
    host: Host,
    options: Options,
    hidden: RwLock<HashSet<u64>>,
}

impl Shared {
    fn load(&self) {
        if !self.options.on("keep") {
            return;
        }
        if let Ok(Some(bytes)) = self.host.storage().and_then(|storage| storage.begin_read(NAMESPACE)?.get(KEY)) {
            *self.hidden.write().unwrap_or_else(PoisonError::into_inner) = decode(&bytes);
        }
    }

    /// Saves the hidden messages while Keep hidden is on, and forgets the
    /// saved ones while it is off.
    fn save(&self) {
        let bytes = encode(&self.hidden.read().unwrap_or_else(PoisonError::into_inner));
        let keep = self.options.on("keep");
        let saved = self.host.storage().and_then(|storage| {
            let mut write = storage.begin_write(NAMESPACE)?;
            if keep { write.put(KEY, &bytes)? } else { write.delete(KEY)? }
            write.commit()
        });
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not save the hidden messages: {status}"));
        }
    }

    fn changed(&self) {
        self.save();
        if let Ok(render) = self.host.render() {
            let _ = render.refresh();
        }
        self.show();
    }

    fn hide(&self, id: u64) {
        if self.hidden.write().unwrap_or_else(PoisonError::into_inner).insert(id) {
            self.host.log(LogLevel::INFO, "hid a message");
            self.changed();
        }
    }

    fn show_all(&self) {
        self.hidden.write().unwrap_or_else(PoisonError::into_inner).clear();
        self.changed();
    }

    /// The row under the options: how many are hidden, and a button that
    /// shows them again.
    fn show(&self) {
        let count = self.hidden.read().unwrap_or_else(PoisonError::into_inner).len();
        let row = match count {
            0 => Row::Text { title: "None hidden".into(), subtitle: String::new() },
            count => Row::Button {
                id: "show".into(),
                title: if count == 1 { "1 message hidden".into() } else { format!("{count} messages hidden") },
                subtitle: String::new(),
                label: "Show again".into(),
            },
        };
        let _ = self.options.set_extra(vec![row]);
    }

    fn setting(&self, id: &str, value: u8) {
        match id {
            "show" => self.show_all(),
            _ => {
                if self.options.handle(id, value) == Ok(true) {
                    self.save();
                }
            }
        }
    }
}

fn clicked(shared: &Shared, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    if let Some(id) = clicked_message(click.target).and_then(|message| id_field(&message, "id")) {
        shared.hide(id);
    }
}

struct HideMessages {
    shared: Arc<Shared>,
}

impl Plugin for HideMessages {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, hidden: RwLock::default() };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.load();
        shared.options.publish("HideMessages", "Hide messages from chat.")?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let render = Arc::clone(shared);
        shared.host.render()?.set(move |shown| answer(&render.hidden.read().unwrap_or_else(PoisonError::into_inner), shown.json))?;
        let menu = Arc::clone(shared);
        let menus = shared.host.menus()?;
        menus.set_handler(move |click| clicked(&menu, click))?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: ITEM, label: "Hide Message", flags: 0, icon: MENU_ICON_NONE }])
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
    fn only_hidden_messages_are_hidden() {
        let hidden: HashSet<u64> = [7].into();
        let json = |id: u64| format!(r#"{{"id":"{id}","channel_id":"2","author":{{"id":"3"}},"content":"x"}}"#);
        assert_eq!(answer(&hidden, &json(7)).as_deref(), Some(r#"{"hide":true}"#));
        assert_eq!(answer(&hidden, &json(8)), None);
    }
}
