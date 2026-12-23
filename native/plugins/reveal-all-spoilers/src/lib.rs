//! RevealAllSpoilers: Equicord's plugin of the same name for Phoenix.
//! Reveal Spoilers on a message's menu draws its text spoilers revealed;
//! Reveal Spoilers in Chat does it for every message in the conversation up
//! to then. Both last until Phoenix restarts, and are on the menu once a
//! message with spoiler bars was drawn.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_TEXT, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Shown, Status,
    export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    clicked_message, code_spans, id_field,
    render::{Change, message},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

const MESSAGE: &str = "message";
const CHAT: &str = "chat";

const OPTIONS: &[Opt] = &[
    Opt::switch(MESSAGE, "Reveal Spoilers", "", true),
    Opt::switch(CHAT, "Reveal Spoilers in Chat", "", true),
];

const DISCORD_EPOCH: u64 = 1_420_070_400_000;

/// The largest message ID Discord could have given by now.
fn newest_id_now() -> u64 {
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64);
    (millis.saturating_sub(DISCORD_EPOCH) << 22) | ((1 << 22) - 1)
}

/// `text` with its spoiler bars taken away, or `None` if it has no
/// spoilers. Bars inside code are left, and a spoiler may hold code.
fn reveal(text: &str) -> Option<String> {
    let mut bars = Vec::new();
    for (code, part) in code_spans(text) {
        if code {
            continue;
        }
        let start = part.as_ptr() as usize - text.as_ptr() as usize;
        let mut from = 0;
        while let Some(at) = part[from..].find("||") {
            bars.push(start + from + at);
            from += at + 2;
        }
    }
    // Bars pair in order; an empty pair is not a spoiler, and one left over
    // is drawn as typed.
    let mut taken = Vec::new();
    for &[open, close] in bars.as_chunks::<2>().0 {
        if close > open + 2 {
            taken.extend([open, close]);
        }
    }
    if taken.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for at in taken {
        out.push_str(&text[last..at]);
        last = at + 2;
    }
    out.push_str(&text[last..]);
    Some(out)
}

/// What is revealed: messages, and chats up to a message ID.
#[derive(Default)]
struct Revealed {
    messages: HashSet<u64>,
    chats: HashMap<u64, u64>,
}

impl Revealed {
    fn covers(&self, id: u64, channel: u64) -> bool {
        self.messages.contains(&id) || self.chats.get(&channel).is_some_and(|&until| id <= until)
    }
}

/// The renderer's answer for the message `id` in `channel`, described by
/// `json`.
fn answer(revealed: &Revealed, id: u64, channel: u64, json: &str) -> Option<String> {
    if !revealed.covers(id, channel) {
        return None;
    }
    Change::content(reveal(&message(json)?.content)?).answer()
}

struct Shared {
    host: Host,
    options: Options,
    revealed: RwLock<Revealed>,
    /// Whether any message drawn had spoiler bars.
    any: AtomicBool,
}

impl Shared {
    fn render(&self, shown: &Shown<'_>) -> Option<String> {
        if !shown.json.contains("||") {
            return None;
        }
        if !self.any.swap(true, Ordering::Relaxed) {
            self.show_items();
        }
        answer(&self.revealed.read().unwrap_or_else(PoisonError::into_inner), shown.message, shown.channel, shown.json)
    }

    fn show_items(&self) {
        if !self.any.load(Ordering::Relaxed) {
            return;
        }
        let mut items = Vec::new();
        if self.options.on(MESSAGE) {
            items.push(MenuItem {
                menu: MENU_MESSAGE,
                id: MESSAGE,
                label: "Reveal Spoilers",
                flags: MENU_ITEM_NEEDS_TEXT,
                icon: MENU_ICON_NONE,
            });
        }
        if self.options.on(CHAT) {
            items.push(MenuItem { menu: MENU_MESSAGE, id: CHAT, label: "Reveal Spoilers in Chat", flags: 0, icon: MENU_ICON_NONE });
        }
        if let Err(status) = self.host.menus().and_then(|menus| menus.set_items(&items)) {
            self.host.log(LogLevel::WARN, &format!("could not set the menu items: {status}"));
        }
    }

    fn clicked(&self, click: &MenuClick<'_>) {
        let Some(message) = clicked_message(click.target) else { return };
        let mut revealed = self.revealed.write().unwrap_or_else(PoisonError::into_inner);
        match click.item {
            MESSAGE => {
                let Some(id) = id_field(&message, "id") else { return };
                revealed.messages.insert(id);
            }
            CHAT => {
                let Some(channel) = id_field(&message, "channel_id") else { return };
                revealed.chats.insert(channel, newest_id_now());
            }
            _ => return,
        }
        drop(revealed);
        self.host.log(LogLevel::INFO, "revealed spoilers");
        if let Ok(render) = self.host.render() {
            let _ = render.refresh();
        }
    }
}

struct RevealAllSpoilers {
    shared: Arc<Shared>,
}

impl Plugin for RevealAllSpoilers {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, revealed: RwLock::default(), any: AtomicBool::new(false) };
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("RevealAllSpoilers", "Reveal every spoiler in a message, or in the whole chat.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let render = Arc::clone(shared);
        shared.host.render()?.set(move |shown| render.render(shown))?;
        let menu = Arc::clone(shared);
        shared.host.menus()?.set_handler(move |click| menu.clicked(click))
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value) == Ok(true)
        {
            shared.show_items();
        }
    });
}

export_plugin! {
    type: RevealAllSpoilers,
    id: "protonncord.reveal-all-spoilers",
    name: "RevealAllSpoilers",
    version: "0.1.0",
    capabilities: ["menus", "render", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoiler_bars_go() {
        assert_eq!(reveal("a ||b|| c ||d||").as_deref(), Some("a b c d"));
        assert_eq!(reveal("||`code`||").as_deref(), Some("`code`"));
        assert_eq!(reveal("`||not||` ||yes||").as_deref(), Some("`||not||` yes"));
        assert_eq!(reveal("||one|| ||left").as_deref(), Some("one ||left"));
        assert_eq!(reveal("|||| plain"), None);
        assert_eq!(reveal("no spoilers"), None);
    }

    #[test]
    fn a_chat_is_revealed_up_to_when_it_was_asked() {
        let mut revealed = Revealed::default();
        revealed.messages.insert(5);
        revealed.chats.insert(2, 100);
        assert!(revealed.covers(5, 9));
        assert!(revealed.covers(100, 2));
        assert!(!revealed.covers(101, 2));
        assert!(!revealed.covers(6, 3));
        let json = r#"{"id":"5","channel_id":"9","author":{"id":"3"},"content":"||x||"}"#;
        assert_eq!(answer(&revealed, 5, 9, json).as_deref(), Some(r#"{"content":"x"}"#));
        assert_eq!(answer(&revealed, 6, 9, json), None);
    }

    #[test]
    fn now_is_after_any_message_sent() {
        assert!(newest_id_now() > 1_300_000_000_000_000_000);
    }
}
