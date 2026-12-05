//! LastActive: Equicord's plugin of the same name for Phoenix. A channel's
//! menu gets Your Last Message, and a message's menu Author's Last Message:
//! each finds the newest message of that person in the conversation with
//! Discord's search and moves the chat to it.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_CHANNEL, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, NOT_FOUND, Plugin, SettingsItem,
    Status, export_plugin,
};
use protonncord_plugin_kit::{clicked_id, clicked_message, id_field, serde_json::Value};

const YOURS: &str = "yours";
const AUTHORS: &str = "authors";

const ITEMS: [MenuItem<'static>; 2] = [
    MenuItem { menu: MENU_CHANNEL, id: YOURS, label: "Your Last Message", flags: 0, icon: MENU_ICON_NONE },
    MenuItem { menu: MENU_MESSAGE, id: AUTHORS, label: "Author's Last Message", flags: 0, icon: MENU_ICON_NONE },
];

/// The conversation and whose message to find, from a click.
fn wanted(item: &str, target: &str, account: impl FnOnce() -> Option<u64>) -> Option<(u64, u64)> {
    match item {
        YOURS => Some((clicked_id(target, "channel")?, account()?)),
        AUTHORS => {
            let message = clicked_message(target)?;
            let author = match message.get("author")? {
                Value::Object(author) => id_field(author, "id")?,
                _ => return None,
            };
            Some((id_field(&message, "channel_id")?, author))
        }
        _ => None,
    }
}

/// The newest message by `author` in a `search` answer.
fn newest_by(answer: &str, author: u64) -> Option<u64> {
    let answer: Value = protonncord_plugin_kit::serde_json::from_str(answer).ok()?;
    answer["messages"]
        .as_array()?
        .iter()
        .filter(|message| message["author"]["id"].as_str().and_then(|id| id.parse().ok()) == Some(author))
        .filter_map(|message| message["id"].as_str()?.parse::<u64>().ok())
        .max()
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    let account = || host.messaging().and_then(|messaging| messaging.account()).ok().filter(|&id| id != 0);
    let Some((channel, author)) = wanted(click.item, click.target, account) else { return };
    let Ok(chat) = host.chat() else { return };
    let found = chat
        .search(channel, &format!(r#"{{"author_id":"{author}","sort_order":"desc"}}"#))
        .and_then(|answer| newest_by(&answer, author).ok_or(NOT_FOUND))
        .and_then(|message| chat.jump(channel, message));
    match found {
        Ok(()) => host.log(LogLevel::INFO, "jumped to a last message"),
        Err(NOT_FOUND) => host.log(LogLevel::INFO, "found no message by them here"),
        Err(status) => host.log(LogLevel::WARN, &format!("could not find their last message: {status}")),
    }
}

struct LastActive {
    host: Host,
}

impl Plugin for LastActive {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("LastActive", "Jump to someone's newest message in a conversation.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Menu items",
            subtitle: "Your Last Message on a channel's menu, Author's Last Message on a message's menu",
        }])?;
        let menus = self.host.menus()?;
        let host = self.host;
        menus.set_handler(move |click| clicked(host, click))?;
        menus.set_items(&ITEMS)
    }
}

export_plugin! {
    type: LastActive,
    id: "protonncord.last-active",
    name: "LastActive",
    version: "0.1.0",
    capabilities: ["menus", "chat", "messaging", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_names_the_conversation_and_the_person() {
        let message = r#"{"message":{"id":"7","channel_id":"6","author":{"id":"3"}}}"#;
        assert_eq!(wanted(AUTHORS, message, || None), Some((6, 3)));
        assert_eq!(wanted(YOURS, r#"{"channel":{"id":"5"}}"#, || Some(9)), Some((5, 9)));
        assert_eq!(wanted(YOURS, r#"{"channel":{"id":"5"}}"#, || None), None);
        // Without read_selected a message has no author.
        assert_eq!(wanted(AUTHORS, r#"{"message":{"id":"7","channel_id":"6"}}"#, || None), None);
    }

    #[test]
    fn the_newest_message_by_the_author_is_taken() {
        let answer = r#"{"total_results":3,"messages":[
            {"id":"50","author":{"id":"3"}},{"id":"80","author":{"id":"4"}},{"id":"70","author":{"id":"3"}}]}"#;
        assert_eq!(newest_by(answer, 3), Some(70));
        assert_eq!(newest_by(answer, 5), None);
        assert_eq!(newest_by("{}", 3), None);
    }
}
