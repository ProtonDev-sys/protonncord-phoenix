//! UnsuppressEmbeds: Vencord's plugin of the same name for Phoenix. A
//! message's menu gets Unsuppress Embeds, which brings back the link embeds
//! someone took off it, and Suppress Embeds, which takes them off. Discord
//! lets the author, and those who may manage messages, do either.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_NONE, MENU_MESSAGE, MESSAGE_FLAG_SUPPRESS_EMBEDS, MenuClick, MenuItem, Plugin,
    SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{clicked_message, id_field, serde_json::Value};

const SHOW: &str = "unsuppress";
const HIDE: &str = "suppress";

/// The message's flags with its embeds shown, or hidden with `suppress`;
/// `None` when they already are.
fn new_flags(flags: u64, suppress: bool) -> Option<u64> {
    let changed = if suppress { flags | MESSAGE_FLAG_SUPPRESS_EMBEDS } else { flags & !MESSAGE_FLAG_SUPPRESS_EMBEDS };
    (changed != flags).then_some(changed)
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    let suppress = match click.item {
        HIDE => true,
        SHOW => false,
        _ => return,
    };
    let Some(message) = clicked_message(click.target) else { return };
    let (Some(id), Some(channel)) = (id_field(&message, "id"), id_field(&message, "channel_id")) else { return };
    let flags = message.get("flags").and_then(Value::as_u64).unwrap_or(0);
    let Some(flags) = new_flags(flags, suppress) else {
        host.log(LogLevel::INFO, if suppress { "the embeds are already hidden" } else { "the embeds are already shown" });
        return;
    };
    match host.chat().and_then(|chat| chat.set_flags(channel, id, flags)) {
        Ok(()) => host.log(LogLevel::INFO, if suppress { "suppressed a message's embeds" } else { "unsuppressed a message's embeds" }),
        Err(status) => host.log(LogLevel::WARN, &format!("Discord did not change the message's embeds: {status}")),
    }
}

struct UnsuppressEmbeds {
    host: Host,
}

impl Plugin for UnsuppressEmbeds {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("UnsuppressEmbeds", "Show or hide a message's link embeds from its menu.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Menu items",
            subtitle: "Unsuppress Embeds and Suppress Embeds, on your messages and where you may manage messages",
        }])?;
        let menus = self.host.menus()?;
        let host = self.host;
        menus.set_handler(move |click| clicked(host, click))?;
        menus.set_items(&[
            MenuItem { menu: MENU_MESSAGE, id: SHOW, label: "Unsuppress Embeds", flags: 0, icon: MENU_ICON_NONE },
            MenuItem { menu: MENU_MESSAGE, id: HIDE, label: "Suppress Embeds", flags: 0, icon: MENU_ICON_NONE },
        ])
    }
}

export_plugin! {
    type: UnsuppressEmbeds,
    id: "protonncord.unsuppress-embeds",
    name: "UnsuppressEmbeds",
    version: "0.1.0",
    capabilities: ["menus", "chat", "settings"]
}

#[cfg(test)]
mod tests {
    use super::new_flags;

    #[test]
    fn only_the_embed_flag_changes() {
        assert_eq!(new_flags(4, false), Some(0));
        assert_eq!(new_flags(4 | 4096, false), Some(4096));
        assert_eq!(new_flags(0, true), Some(4));
        assert_eq!(new_flags(0, false), None);
        assert_eq!(new_flags(4, true), None);
    }
}
