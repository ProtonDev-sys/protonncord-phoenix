//! CopyFileContents: a message with a text file gets Copy File Contents,
//! which downloads the file from Discord's CDN and copies its text.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_COPY, MENU_ITEM_NEEDS_ATTACHMENT, MENU_MESSAGE, MenuClick, MenuItem, Menus, Plugin,
    SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{Attachment, clicked_attachments, clicked_message, id_field};

const ITEM: &str = "copy-file-contents";
/// The largest file copied, as Discord shows a text file whole only up to
/// a size like it.
const MAX_BYTES: u64 = 1024 * 1024;

/// The first text file of a message's attachments.
fn text_file(attachments: &[Attachment]) -> Option<&Attachment> {
    attachments.iter().find(|attachment| attachment.is_text())
}

/// The file's text, if it is UTF-8. A byte order mark is left out.
fn text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(text.strip_prefix('\u{feff}').unwrap_or(text))
}

fn copy(host: Host, target: &str) -> Result<String, String> {
    let channel = clicked_message(target).and_then(|message| id_field(&message, "channel_id")).ok_or("no message")?;
    let attachments = clicked_attachments(target);
    let file = text_file(&attachments).ok_or("that message has no text file")?;
    if file.size > MAX_BYTES {
        return Err(format!("{} is larger than 1 MB", file.filename));
    }
    let bytes = host
        .messaging()
        .and_then(|messaging| messaging.download_attachment(channel, file.id, &file.url, MAX_BYTES as usize))
        .map_err(|status| format!("could not download {}: {status}", file.filename))?;
    let text = text(&bytes).ok_or_else(|| format!("{} is not UTF-8 text", file.filename))?;
    host.desktop()
        .and_then(|desktop| desktop.set_clipboard_text(text))
        .map_err(|status| format!("could not copy {}: {status}", file.filename))?;
    Ok(format!("copied the contents of a file, {} bytes", bytes.len()))
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    match copy(host, click.target) {
        Ok(line) => host.log(LogLevel::INFO, &line),
        Err(line) => host.log(LogLevel::WARN, &line),
    }
}

struct CopyFileContents {
    host: Host,
    menus: Menus,
}

impl Plugin for CopyFileContents {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("CopyFileContents", "Copy the text of a file sent in a message.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Copy File Contents",
            subtitle: "On a message with a text file up to 1 MB: copies its text",
        }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem {
            menu: MENU_MESSAGE,
            id: ITEM,
            label: "Copy File Contents",
            flags: MENU_ITEM_NEEDS_ATTACHMENT,
            icon: MENU_ICON_COPY,
        }])
    }
}

export_plugin! {
    type: CopyFileContents,
    id: "protonncord.copy-file-contents",
    name: "CopyFileContents",
    version: "0.1.0",
    capabilities: ["menus", "messaging", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_text_file_is_copied() {
        let file = |id, filename: &str, content_type: Option<&str>| Attachment {
            id,
            filename: filename.into(),
            url: format!("https://cdn.discordapp.com/{filename}"),
            content_type: content_type.map(str::to_owned),
            size: 1,
        };
        let attachments = [file(1, "cat.png", Some("image/png")), file(2, "notes.txt", Some("text/plain")), file(3, "b.txt", None)];
        assert_eq!(text_file(&attachments).map(|file| file.id), Some(2));
        assert_eq!(text_file(&attachments[..1]), None);
        assert_eq!(text(b"\xef\xbb\xbfhello"), Some("hello"));
        assert_eq!(text(b"\xff"), None);
    }
}
