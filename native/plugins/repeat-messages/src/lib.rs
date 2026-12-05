//! RepeatMessages: Equicord's plugin of the same name for Phoenix. A
//! message's menu gets **Repeat**, which sends its text again in the same
//! conversation, and **Repeat and Reply**, which sends it as a reply to it.
//! Neither pings anyone.
//!
//! The original tells the two apart by whether Shift is held; Phoenix's
//! menus cannot change while open, so each has an item of its own.

use protoncord_phoenix_api::{
    DENIED, Host, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_TEXT, MENU_MESSAGE, MenuClick, MenuItem, POST_NO_PINGS, PcStr,
    Plugin, Status, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{clicked_message, id_field};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "RepeatMessages";
const DESCRIPTION: &str = "Sends a message again from its menu.";
const REPEAT: &str = "repeat";
const REPLY: &str = "repeat-reply";

/// What a click asks for: the conversation, the text, and the message to
/// reply to, or 0.
fn repeat(click: &MenuClick<'_>) -> Option<(u64, String, u64)> {
    if click.item != REPEAT && click.item != REPLY {
        return None;
    }
    let message = clicked_message(click.target)?;
    let text = message.get("content")?.as_str()?.to_owned();
    let channel = id_field(&message, "channel_id")?;
    let reply_to = if click.item == REPLY { id_field(&message, "id")? } else { 0 };
    (!text.trim().is_empty()).then_some((channel, text, reply_to))
}

struct RepeatMessages {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for RepeatMessages {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, &[])?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        self.options.set_extra(vec![
            Row::Section { title: "Message menu".into(), subtitle: String::new() },
            Row::Text { title: "Repeat".into(), subtitle: "Sends the message's text again".into() },
            Row::Text { title: "Repeat and Reply".into(), subtitle: "Sends it again as a reply to it".into() },
        ])?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, actions, menus) = (self.host, self.host.actions()?, self.host.menus()?);
        menus.set_handler(move |click| {
            let Some((channel, text, reply_to)) = repeat(click) else { return };
            match actions.post(channel, &text, reply_to, POST_NO_PINGS) {
                Ok(_) => host.log(LogLevel::INFO, if reply_to == 0 { "repeated a message" } else { "repeated a message as a reply" }),
                Err(DENIED) => host.log(LogLevel::WARN, "cannot repeat a message where Secure Messaging protects the conversation"),
                Err(status) => host.log(LogLevel::WARN, &format!("could not repeat a message: status {status}")),
            }
        })?;
        menus.set_items(&[
            MenuItem { menu: MENU_MESSAGE, id: REPEAT, label: "Repeat", flags: MENU_ITEM_NEEDS_TEXT, icon: MENU_ICON_NONE },
            MenuItem { menu: MENU_MESSAGE, id: REPLY, label: "Repeat and Reply", flags: MENU_ITEM_NEEDS_TEXT, icon: MENU_ICON_NONE },
        ])
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<RepeatMessages>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: RepeatMessages,
    id: "protonncord.repeat-messages",
    name: "RepeatMessages",
    version: "0.1.0",
    capabilities: ["menus", "actions", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click<'a>(item: &'a str, target: &'a str) -> MenuClick<'a> {
        MenuClick { menu: MENU_MESSAGE, item, target }
    }

    #[test]
    fn a_click_repeats_the_text_and_may_reply() {
        let target = r#"{"message":{"id":"7","channel_id":"5","content":"hello"}}"#;
        assert_eq!(repeat(&click(REPEAT, target)), Some((5, "hello".into(), 0)));
        assert_eq!(repeat(&click(REPLY, target)), Some((5, "hello".into(), 7)));
        assert_eq!(repeat(&click("other", target)), None);
        assert_eq!(repeat(&click(REPEAT, r#"{"message":{"id":"7","channel_id":"5","content":" "}}"#)), None);
        assert_eq!(repeat(&click(REPEAT, r#"{"message":{"id":"7","channel_id":"5"}}"#)), None);
    }
}
