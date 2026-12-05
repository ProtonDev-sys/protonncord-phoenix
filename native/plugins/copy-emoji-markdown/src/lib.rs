//! CopyEmojiMarkdown: a right-click on a server emoji in a message gets
//! Copy Emoji Markdown, which copies `<:name:id>`, or `<a:name:id>` for an
//! animated one, ready to paste into a message.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_EMOJI, MENU_ICON_COPY, MenuClick, MenuItem, Menus, Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{ClickedEmoji, clicked_emoji};

const ITEM: &str = "copy-emoji-markdown";

/// The emoji's markdown. Phoenix's menu knows only its ID, and the name
/// comes from the message's text; where the text does not write it, any
/// name will do, as Discord draws an emoji by its ID.
fn markdown(emoji: &ClickedEmoji) -> String {
    emoji
        .markdown()
        .unwrap_or_else(|| ClickedEmoji { name: Some("emoji".into()), ..emoji.clone() }.markdown().unwrap_or_default())
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    let Some(emoji) = clicked_emoji(click.target) else {
        host.log(LogLevel::INFO, "that menu was not opened on a server emoji");
        return;
    };
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&markdown(&emoji))) {
        Ok(()) => host.log(LogLevel::INFO, "copied an emoji's markdown"),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the emoji's markdown: {status}")),
    }
}

struct CopyEmojiMarkdown {
    host: Host,
    menus: Menus,
}

impl Plugin for CopyEmojiMarkdown {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("CopyEmojiMarkdown", "Copy a server emoji's markdown from its menu.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Copy Emoji Markdown",
            subtitle: "On a server emoji in a message: copies <:name:id>, or <a:name:id> for an animated one",
        }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem { menu: MENU_EMOJI, id: ITEM, label: "Copy Emoji Markdown", flags: 0, icon: MENU_ICON_COPY }])
    }
}

export_plugin! {
    type: CopyEmojiMarkdown,
    id: "protonncord.copy-emoji-markdown",
    name: "CopyEmojiMarkdown",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_markdown_names_the_emoji_where_the_text_does() {
        let named = ClickedEmoji { id: 42, name: Some("wave".into()), animated: false };
        assert_eq!(markdown(&named), "<:wave:42>");
        let animated = ClickedEmoji { animated: true, ..named };
        assert_eq!(markdown(&animated), "<a:wave:42>");
        assert_eq!(markdown(&ClickedEmoji { id: 42, name: None, animated: false }), "<:emoji:42>");
    }
}
