//! CopyAttachmentLinks: a message with attachments gets Copy Attachment
//! Links, which copies their links one per line, and Copy as Markdown
//! Links, which copies each as `[name](link)`.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_COPY, MENU_ICON_LINK, MENU_ITEM_NEEDS_ATTACHMENT, MENU_MESSAGE, MenuClick, MenuItem, Menus,
    Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{Attachment, clicked_attachments};

const LINKS: &str = "copy-attachment-links";
const MARKDOWN: &str = "copy-attachment-markdown";

/// The attachments' links, one per line.
fn links(attachments: &[Attachment]) -> String {
    attachments.iter().map(|attachment| attachment.url.as_str()).collect::<Vec<_>>().join("\n")
}

/// The attachments as Markdown links, one per line. Brackets in a name
/// would end the link's text early, so they are escaped.
fn markdown(attachments: &[Attachment]) -> String {
    attachments
        .iter()
        .map(|attachment| {
            let name = attachment.filename.replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]");
            format!("[{name}]({})", attachment.url)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    let text = match click.item {
        LINKS => links,
        MARKDOWN => markdown,
        _ => return,
    };
    let attachments = clicked_attachments(click.target);
    if attachments.is_empty() {
        host.log(LogLevel::INFO, "that message has no attachment to copy");
        return;
    }
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&text(&attachments))) {
        Ok(()) if attachments.len() == 1 => host.log(LogLevel::INFO, "copied an attachment's link"),
        Ok(()) => host.log(LogLevel::INFO, &format!("copied {} attachments' links", attachments.len())),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the attachment links: {status}")),
    }
}

struct CopyAttachmentLinks {
    host: Host,
    menus: Menus,
}

impl Plugin for CopyAttachmentLinks {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("CopyAttachmentLinks", "Copy the links of a message's attachments.")?;
        settings.set_items(&[
            SettingsItem::Text { title: "Copy Attachment Links", subtitle: "On a message with attachments: their links, one per line" },
            SettingsItem::Text { title: "Copy as Markdown Links", subtitle: "Each as [name](link), one per line" },
        ])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        let item = |id, label, icon| MenuItem { menu: MENU_MESSAGE, id, label, flags: MENU_ITEM_NEEDS_ATTACHMENT, icon };
        self.menus.set_items(&[
            item(LINKS, "Copy Attachment Links", MENU_ICON_LINK),
            item(MARKDOWN, "Copy as Markdown Links", MENU_ICON_COPY),
        ])
    }
}

export_plugin! {
    type: CopyAttachmentLinks,
    id: "protonncord.copy-attachment-links",
    name: "CopyAttachmentLinks",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attachment(filename: &str, url: &str) -> Attachment {
        Attachment { id: 1, filename: filename.into(), url: url.into(), ..Attachment::default() }
    }

    #[test]
    fn links_are_one_per_line() {
        let attachments = [attachment("a.txt", "https://cdn.discordapp.com/a.txt"), attachment("b [1].png", "https://cdn.discordapp.com/b.png")];
        assert_eq!(links(&attachments), "https://cdn.discordapp.com/a.txt\nhttps://cdn.discordapp.com/b.png");
        assert_eq!(
            markdown(&attachments),
            "[a.txt](https://cdn.discordapp.com/a.txt)\n[b \\[1\\].png](https://cdn.discordapp.com/b.png)"
        );
    }
}
