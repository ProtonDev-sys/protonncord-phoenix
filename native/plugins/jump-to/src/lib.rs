//! JumpTo: Equicord's plugin of the same name for Phoenix. A channel's menu
//! and a message's menu get Jump to First Message and Jump to Last Message,
//! which move the chat to the start or the end of that conversation.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_CHANNEL, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, Plugin, SettingsItem, Status,
    export_plugin,
};
use protonncord_plugin_kit::{clicked_id, clicked_message, id_field, serde_json::Value};

const FIRST: &str = "first";
const LAST: &str = "last";

const ITEMS: [MenuItem<'static>; 4] = [
    MenuItem { menu: MENU_CHANNEL, id: FIRST, label: "Jump to First Message", flags: 0, icon: MENU_ICON_NONE },
    MenuItem { menu: MENU_CHANNEL, id: LAST, label: "Jump to Last Message", flags: 0, icon: MENU_ICON_NONE },
    MenuItem { menu: MENU_MESSAGE, id: FIRST, label: "Jump to First Message", flags: 0, icon: MENU_ICON_NONE },
    MenuItem { menu: MENU_MESSAGE, id: LAST, label: "Jump to Last Message", flags: 0, icon: MENU_ICON_NONE },
];

/// The conversation a menu was opened in: the channel, or the message's.
fn conversation(target: &str) -> Option<u64> {
    clicked_id(target, "channel").or_else(|| clicked_message(target).and_then(|message| id_field(&message, "channel_id")))
}

/// The newest message's ID in a `history` answer, if there is one.
fn newest(history: &str) -> Option<u64> {
    let messages: Value = protonncord_plugin_kit::serde_json::from_str(history).ok()?;
    let id = messages.as_array()?.first()?.get("id")?;
    id.as_str()?.parse().ok()
}

/// Where to jump: Phoenix shows the messages around any ID, and none is
/// older than the channel's own, so its ID is the start.
fn target(item: &str, channel: u64, history: impl FnOnce() -> Result<String, Status>) -> Result<u64, Status> {
    // Reading the conversation first also tells a channel that has messages
    // from a category or a voice channel, which Discord gives none.
    let last = history()?;
    match item {
        FIRST => Ok(channel),
        _ => Ok(newest(&last).unwrap_or(0)),
    }
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != FIRST && click.item != LAST {
        return;
    }
    let Some(channel) = conversation(click.target) else { return };
    let Ok(chat) = host.chat() else { return };
    let moved = target(click.item, channel, || chat.history(channel, r#"{"limit":1}"#))
        .and_then(|message| chat.jump(channel, message));
    match moved {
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
        settings.publish_page("JumpTo", "Jump to the start or the end of a conversation from its menu.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Menu items",
            subtitle: "Jump to First Message and Jump to Last Message, on a channel's or a message's menu",
        }])?;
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
    fn the_conversation_is_the_channel_or_the_messages() {
        assert_eq!(conversation(r#"{"channel":{"id":"5"}}"#), Some(5));
        assert_eq!(conversation(r#"{"message":{"id":"7","channel_id":"6"}}"#), Some(6));
        assert_eq!(conversation(r#"{"user":{"id":"5"}}"#), None);
    }

    #[test]
    fn first_is_the_channels_own_id_and_last_the_newest_message() {
        let history = || Ok(r#"[{"id":"900","content":"x"}]"#.to_owned());
        assert_eq!(target(FIRST, 5, history), Ok(5));
        assert_eq!(target(LAST, 5, history), Ok(900));
        // An empty channel: its newest messages.
        assert_eq!(target(LAST, 5, || Ok("[]".to_owned())), Ok(0));
        // A channel Discord gives no messages for: no jump.
        assert_eq!(target(FIRST, 5, || Err(protoncord_phoenix_api::DENIED)), Err(protoncord_phoenix_api::DENIED));
    }
}
