//! ZipPreview: a message with a ZIP archive gets Show ZIP Contents, which
//! downloads the archive and lists what it holds, with sizes, in a window.
//! Nothing is taken out of it.

use protoncord_phoenix_api::{
    Dialog, Host, LogLevel, MENU_ICON_DETAILS, MENU_ITEM_NEEDS_ATTACHMENT, MENU_MESSAGE, MenuClick, MenuItem, Menus,
    Plugin, Status, export_plugin,
};
use protonncord_plugin_kit::{
    Attachment, clicked_attachments, clicked_message, id_field, one_line,
    zip::{self, Entry},
};

const ITEM: &str = "show-zip-contents";
/// The largest archive downloaded to be listed.
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The most entries listed; the rest are counted.
const MAX_LISTED: usize = 200;

fn is_zip(attachment: &Attachment) -> bool {
    let kind = attachment.content_type.as_deref().unwrap_or_default().split(';').next().unwrap_or_default().trim();
    ["application/zip", "application/x-zip-compressed"].iter().any(|zip| kind.eq_ignore_ascii_case(zip))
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

/// An archive's text: one line a file, then how many there are.
fn listing(entries: &[Entry]) -> String {
    let files: Vec<&Entry> = entries.iter().filter(|entry| !entry.is_folder()).collect();
    let line = |entry: &&Entry| format!("{}  ({})", entry.name.replace(char::is_control, " "), size(entry.size));
    let mut lines: Vec<String> = files.iter().take(MAX_LISTED).map(line).collect();
    if files.len() > MAX_LISTED {
        lines.push(format!("and {} more", files.len() - MAX_LISTED));
    }
    let total: u64 = files.iter().map(|entry| entry.size).sum();
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.push(match files.len() {
        0 => "No files".to_owned(),
        1 => format!("1 file, {}", size(total)),
        count => format!("{count} files, {}", size(total)),
    });
    lines.join("\n")
}

/// What an archive holds, or what to say where that cannot be read.
fn read(host: Host, channel: u64, archive: &Attachment) -> Result<Vec<Entry>, &'static str> {
    if archive.size > MAX_BYTES {
        return Err("It is over 64 MB, too large to look into.");
    }
    let bytes = host
        .messaging()
        .and_then(|messaging| messaging.download_attachment(channel, archive.id, &archive.url, MAX_BYTES as usize))
        .map_err(|status| {
            host.log(LogLevel::WARN, &format!("could not download a ZIP archive: {status}"));
            "It could not be downloaded."
        })?;
    zip::list(&bytes).ok_or("It is not a ZIP archive that can be read.")
}

/// The window's title and text for the message's archives, by name: one
/// under its own, several each under theirs.
fn window(archives: &[(&str, String)]) -> (String, String) {
    match archives {
        [] => ("ZIP contents".into(), "This message has no ZIP archive.".into()),
        [(name, text)] => (one_line(name, 100), text.clone()),
        several => {
            let texts: Vec<String> = several.iter().map(|(name, text)| format!("{}\n\n{text}", one_line(name, 100))).collect();
            ("ZIP contents".into(), texts.join("\n\n\n"))
        }
    }
}

fn show(host: Host, target: &str) -> Result<(), Status> {
    let Some(channel) = clicked_message(target).and_then(|message| id_field(&message, "channel_id")) else { return Ok(()) };
    let attachments = clicked_attachments(target);
    let archives: Vec<(&str, String)> = attachments
        .iter()
        .filter(|attachment| is_zip(attachment))
        .map(|archive| {
            let text = match read(host, channel, archive) {
                Ok(entries) => {
                    host.log(LogLevel::INFO, &format!("listed a ZIP archive of {} entries", entries.len()));
                    listing(&entries)
                }
                Err(why) => why.to_owned(),
            };
            (archive.filename.as_str(), text)
        })
        .collect();
    let (title, body) = window(&archives);
    host.desktop()?.show(&Dialog { title: &title, body: &body, markdown: false, buttons: &[], image: None, active: None })?;
    Ok(())
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    if let Err(status) = show(host, click.target) {
        host.log(LogLevel::WARN, &format!("could not show the list: {status}"));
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
        assert!(is_zip(&file("a", Some("application/x-zip-compressed"))));
        assert!(!is_zip(&file("a.txt", Some("text/plain"))));
        assert!(!is_zip(&file("a.tar.gz", Some("application/gzip"))));
        let entries = [
            Entry { name: "docs/".into(), size: 0 },
            Entry { name: "docs/readme.txt".into(), size: 2048 },
            Entry { name: "a.bin".into(), size: 3 },
        ];
        assert_eq!(listing(&entries), "docs/readme.txt  (2.0 KB)\na.bin  (3 B)\n\n2 files, 2.0 KB");
        assert_eq!(listing(&[]), "No files");
        assert!(listing(&[Entry { name: "a\nb".into(), size: 1 }]).starts_with("a b  (1 B)\n"));
    }

    #[test]
    fn one_archive_is_the_windows_title_and_several_are_named_in_it() {
        assert_eq!(window(&[]).1, "This message has no ZIP archive.");
        assert_eq!(window(&[("a.zip", "No files".into())]), ("a.zip".into(), "No files".into()));
        let (title, body) = window(&[("a.zip", "No files".into()), ("b.zip", "It could not be downloaded.".into())]);
        assert_eq!((title.as_str(), body.as_str()), ("ZIP contents", "a.zip\n\nNo files\n\n\nb.zip\n\nIt could not be downloaded."));
        // The host takes no title over 120 characters.
        assert_eq!(window(&[(&"a".repeat(300), String::new())]).0.chars().count(), 101);
    }
}
