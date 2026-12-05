//! ImageLink: Equicord's plugin of the same name for Phoenix. A message
//! that is only a link to an image is drawn with the link as well as the
//! image, where Phoenix would show the image alone.

use protoncord_phoenix_api::{Host, Plugin, SettingsItem, Status, export_plugin};
use protonncord_plugin_kit::render::{Change, Message, message};

/// What is added after the link: drawn as nothing, it keeps the text from
/// being only the link.
const KEEP: char = '\u{200b}';

/// Whether `text` is one web link and nothing else.
fn only_a_link(text: &str) -> bool {
    let text = text.trim();
    (text.starts_with("https://") || text.starts_with("http://")) && !text.contains(char::is_whitespace)
}

fn keep_the_link(message: &Message) -> Option<Change> {
    (message.embeds > 0 && only_a_link(&message.content)).then(|| Change::content(format!("{}{KEEP}", message.content)))
}

struct ImageLink {
    host: Host,
}

impl Plugin for ImageLink {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("ImageLink", "A message that is only a link to an image shows the link as well as the image.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Image links",
            subtitle: "Shown above the image, in messages that are only the link",
        }])?;
        self.host.render()?.set(|shown| keep_the_link(&message(shown.json)?)?.answer())
    }
}

export_plugin! {
    type: ImageLink,
    id: "protonncord.image-link",
    name: "ImageLink",
    version: "0.1.0",
    capabilities: ["render", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(content: &str, embeds: usize) -> Message {
        Message { content: content.into(), embeds, ..Message::default() }
    }

    #[test]
    fn a_lone_image_link_is_kept() {
        let change = keep_the_link(&shown("https://example.org/cat.png", 1)).expect("a change");
        assert_eq!(change.content.as_deref(), Some("https://example.org/cat.png\u{200b}"));
    }

    #[test]
    fn other_messages_are_left() {
        assert!(keep_the_link(&shown("https://example.org/cat.png", 0)).is_none());
        assert!(keep_the_link(&shown("look https://example.org/cat.png", 1)).is_none());
        assert!(keep_the_link(&shown("<https://example.org/cat.png>", 1)).is_none());
        assert!(keep_the_link(&shown("", 1)).is_none());
    }
}
