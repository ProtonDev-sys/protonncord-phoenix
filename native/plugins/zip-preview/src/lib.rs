//! ZipPreview: a message with a ZIP archive gets Show ZIP Contents, which
//! downloads the archive and lists what it holds, with sizes, in a
//! dialog. Nothing is taken out of it.

use protoncord_phoenix_api::{
    Dialog, Host, LogLevel, MENU_ICON_DETAILS, MENU_ITEM_NEEDS_ATTACHMENT, MENU_MESSAGE, MenuClick, MenuItem, Menus,
    Plugin, SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{
    Attachment, clicked_attachments, clicked_message, id_field,
    zip::{self, Entry},
};

const ITEM: &str = "show-zip-contents";
/// The largest archive downloaded to be listed.
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The most entries listed; the rest are counted.
const MAX_LISTED: usize = 200;

fn is_zip(attachment: &Attachment) -> bool {
    attachment.content_type.as_deref().is_some_and(|kind| kind.contains("zip"))
        || attachment.filename.to_ascii_lowercase().ends_with(".zip")
}

/// A size as people read it.
fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// The dialog's text: one line a file, then how many there are.
fn listing(entries: &[Entry]) -> String {
    let files: Vec<&Entry> = entries.iter().filter(|entry| !entry.is_folder()).collect();
    let mut lines: Vec<String> = files.iter().take(MAX_LISTED).map(|entry| format!("{}  ({})", entry.name, size(entry.size))).collect();
    if files.len() > MAX_LISTED {
        lines.push(format!("and {} more", files.len() - MAX_LISTED));
    }
    let total: u64 = files.iter().map(|entry| entry.size).sum();
    lines.push(String::new());
    lines.push(match files.len() {
        0 => "No files.".to_owned(),
        1 => format!("1 file, {}.", size(total)),
        count => format!("{count} files, {}.", size(total)),
    });
    lines.join("\n")
}

fn show(host: Host, target: &str) -> Result<String, String> {
    let channel = clicked_message(target).and_then(|message| id_field(&message, "channel_id")).ok_or("no message")?;
    let attachments = clicked_attachments(target);
    let archive = attachments.iter().find(|attachment| is_zip(attachment)).ok_or("that message has no ZIP archive")?;
    if archive.size > MAX_BYTES {
        return Err(format!("{} is larger than 64 MB", archive.filename));
    }
    let bytes = host
        .messaging()
        .and_then(|messaging| messaging.download_attachment(channel, archive.id, &archive.url, MAX_BYTES as usize))
        .map_err(|status| format!("could not download {}: {status}", archive.filename))?;
    let entries = zip::list(&bytes).ok_or_else(|| format!("{} is not a ZIP archive this can read", archive.filename))?;
    let body = listing(&entries);
    let desktop = host.desktop().map_err(|status| format!("cannot show the list: {status}"))?;
    desktop
        .show(&Dialog { title: &archive.filename, body: &body, markdown: false, buttons: &[], image: None, active: None })
        .map_err(|status| format!("could not show the list: {status}"))?;
    Ok(format!("listed a ZIP archive of {} entries", entries.len()))
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    match show(host, click.target) {
        Ok(line) => host.log(LogLevel::INFO, &line),
        Err(line) => host.log(LogLevel::WARN, &line),
    }
}

struct ZipPreview {
    host: Host,
    menus: Menus,
}

impl Plugin for ZipPreview {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("ZipPreview", "See what a ZIP archive sent in a message holds.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Show ZIP Contents",
            subtitle: "On a message with a ZIP archive up to 64 MB: lists its files and their sizes",
        }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem {
            menu: MENU_MESSAGE,
            id: ITEM,
            label: "Show ZIP Contents",
            flags: MENU_ITEM_NEEDS_ATTACHMENT,
            icon: MENU_ICON_DETAILS,
        }])
    }
}

export_plugin! {
    type: ZipPreview,
    id: "protonncord.zip-preview",
    name: "ZipPreview",
    version: "0.1.0",
    capabilities: ["menus", "messaging", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archives_are_found_and_listed() {
        let file = |filename: &str, content_type: Option<&str>| Attachment {
            filename: filename.into(),
            content_type: content_type.map(str::to_owned),
            ..Attachment::default()
        };
        assert!(is_zip(&file("a.ZIP", None)));
        assert!(is_zip(&file("a", Some("application/zip"))));
        assert!(!is_zip(&file("a.txt", Some("text/plain"))));
        let entries = [
            Entry { name: "docs/".into(), size: 0 },
            Entry { name: "docs/readme.txt".into(), size: 2048 },
            Entry { name: "a.bin".into(), size: 3 },
        ];
        assert_eq!(listing(&entries), "docs/readme.txt  (2.0 KB)\na.bin  (3 B)\n\n2 files, 2.0 KB.");
        assert_eq!(listing(&[]), "\nNo files.");
    }
}
