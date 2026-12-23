//! JumpTo: Equicord's plugin of the same name for Phoenix. A message's menu
//! gets Jump to First Message and Jump to Last Message, which move the chat
//! to the start or the end of the conversation.
//!
//! A channel's menu has them in the original. The host can move only the
//! conversation that is open (`chat.jump`), and a plugin is not told which
//! that is without another permission, so there they would do nothing but
//! for one channel in the list.

use protoncord_phoenix_api::{Host, LogLevel, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, Plugin, Status, export_plugin};
use protonncord_plugin_kit::{clicked_message, id_field, serde_json::Value};

const FIRST: &str = "first";
const LAST: &str = "last";

const DESCRIPTION: &str = "Jump to a conversation's first or last message from a message's menu.";
const ITEMS: [MenuItem<'static>; 2] = [
    MenuItem { menu: MENU_MESSAGE, id: FIRST, label: "Jump to First Message", flags: 0, icon: MENU_ICON_NONE },
    MenuItem { menu: MENU_MESSAGE, id: LAST, label: "Jump to Last Message", flags: 0, icon: MENU_ICON_NONE },
];

/// The conversation of the message a menu was opened on.
fn conversation(target: &str) -> Option<u64> {
    clicked_message(target).and_then(|message| id_field(&message, "channel_id"))
}

/// The newest message's ID in a `history` answer, if there is one.
fn newest(history: &str) -> Option<u64> {
    let messages: Value = protonncord_plugin_kit::serde_json::from_str(history).ok()?;
    let id = messages.as_array()?.first()?.get("id")?;
    id.as_u64().or_else(|| id.as_str()?.parse().ok())
}

/// Where to jump: Phoenix shows the messages around any ID, and none is
/// older than the channel's own, so its ID is the start.
fn target(item: &str, channel: u64, history: impl FnOnce() -> Result<String, Status>) -> u64 {
    match item {
        FIRST => channel,
        // Where the newest message is not known, 0 is Phoenix's own way to
        // the end, which marks none.
        _ => history().ok().and_then(|history| newest(&history)).unwrap_or(0),
    }
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != FIRST && click.item != LAST {
        return;
    }
    let Some(channel) = conversation(click.target) else { return };
    let Ok(chat) = host.chat() else { return };
    let message = target(click.item, channel, || chat.history(channel, r#"{"limit":1}"#));
    match chat.jump(channel, message) {
        Ok(()) => host.log(LogLevel::INFO, &format!("jumped to the {} message", click.item)),
        Err(status) => host.log(LogLevel::WARN, &format!("could not jump: {status}")),
    }
}

struct JumpTo {
    host: Host,
}

impl Plugin for JumpTo {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("JumpTo", DESCRIPTION)?;
        let menus = self.host.menus()?;
        let host = self.host;
        menus.set_handler(move |click| clicked(host, click))?;
        menus.set_items(&ITEMS)
    }
}

export_plugin! {
    type: JumpTo,
    id: "protonncord.jump-to",
    name: "JumpTo",
    version: "0.1.0",
    capabilities: ["menus", "chat", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_conversation_is_the_messages() {
        assert_eq!(conversation(r#"{"message":{"id":"7","channel_id":"6"}}"#), Some(6));
        assert_eq!(conversation(r#"{"user":{"id":"5"}}"#), None);
    }

    #[test]
    fn first_is_the_channels_own_id_and_last_the_newest_message() {
        let history = || Ok(r#"[{"id":"900","content":"x"}]"#.to_owned());
        assert_eq!(target(FIRST, 5, history), 5);
        assert_eq!(target(LAST, 5, history), 900);
        assert_eq!(target(LAST, 5, || Ok(r#"[{"id":900}]"#.to_owned())), 900);
        // Discord's answer not to be had: the end, all the same.
        assert_eq!(target(LAST, 5, || Ok("[]".to_owned())), 0);
        assert_eq!(target(LAST, 5, || Err(protoncord_phoenix_api::ERROR)), 0);
    }
}
