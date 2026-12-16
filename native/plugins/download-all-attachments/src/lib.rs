//! DownloadAllAttachments: a message with attachments gets Download All
//! Attachments. It downloads them from Discord's CDN and asks where to
//! save them: one file as itself, several in one ZIP archive.

use protoncord_phoenix_api::{
    Host, INVALID_ARGUMENT, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_ATTACHMENT, MENU_MESSAGE, MenuClick, MenuItem, Menus, Plugin,
    SettingsItem, Status, export_plugin,
};
use protonncord_plugin_kit::{Attachment, clicked_attachments, clicked_message, id_field, zip};
use std::collections::HashSet;

const ITEM: &str = "download-all-attachments";
/// Matches the host's desktop_save_file limit, including ZIP headers.
const MAX_SAVE: u64 = 192 << 20;
const ZIP_END: u64 = 22;
const TOO_LARGE: &str = "those attachments exceed the 192 MiB save limit";

fn with_zip_entry(total: u64, size: u64, name: &str) -> Option<u64> {
    // Stored ZIP: local header, directory header, and the name in both.
    total.checked_add(size)?.checked_add(76 + 2 * name.len() as u64).filter(|&bytes| bytes <= MAX_SAVE)
}

/// The files' names made unique, ignoring case, as `name_1.ext`, and
/// stripped of what Windows does not allow in a name.
fn unique_names(names: &[&str]) -> Vec<String> {
    let mut used = HashSet::new();
    names
        .iter()
        .map(|name| {
            let clean: String =
                name.chars().map(|character| if r#"<>:"/\|?*"#.contains(character) || character.is_control() { '_' } else { character }).collect();
            let clean = if clean.trim().is_empty() { "attachment".to_owned() } else { clean };
            let (base, extension) = match clean.rfind('.') {
                Some(dot) if dot > 0 => (&clean[..dot], &clean[dot..]),
                _ => (clean.as_str(), ""),
            };
            let mut name = clean.clone();
            let mut index = 1;
            while !used.insert(name.to_lowercase()) {
                name = format!("{base}_{index}{extension}");
                index += 1;
            }
            name
        })
        .collect()
}

fn download(host: Host, target: &str) -> Result<String, String> {
    let message = clicked_message(target).ok_or("no message")?;
    let (channel, id) = (id_field(&message, "channel_id").ok_or("no channel")?, id_field(&message, "id").ok_or("no id")?);
    let attachments: Vec<Attachment> = clicked_attachments(target);
    if attachments.is_empty() {
        return Err("that message has no attachment".into());
    }
    let names = unique_names(&attachments.iter().map(|attachment| attachment.filename.as_str()).collect::<Vec<_>>());
    let archive_required = attachments.len() > 1;
    let fits = if archive_required {
        attachments.iter().zip(&names).try_fold(ZIP_END, |total, (attachment, name)| with_zip_entry(total, attachment.size, name)).is_some()
    } else {
        attachments[0].size <= MAX_SAVE
    };
    if !fits {
        return Err(TOO_LARGE.into());
    }
    let messaging = host.messaging().map_err(|status| format!("cannot download: {status}"))?;
    let mut archive_size = ZIP_END;
    let mut files = Vec::new();
    for (attachment, name) in attachments.iter().zip(names) {
        // Discord's size may be a little off; allow some room.
        let most = (attachment.size + 1024 * 1024).min(MAX_SAVE) as usize;
        match messaging.download_attachment(channel, attachment.id, &attachment.url, most) {
            Ok(bytes) => {
                if archive_required {
                    archive_size = with_zip_entry(archive_size, bytes.len() as u64, &name).ok_or(TOO_LARGE)?;
                }
                files.push((name, bytes));
            }
            Err(status) => host.log(LogLevel::WARN, &format!("could not download {name}: {status}")),
        }
    }
    let (got, all) = (files.len(), attachments.len());
    if got == 0 {
        return Err("could not download any attachment".into());
    }
    let desktop = host.desktop().map_err(|status| format!("could not save: {status}"))?;
    let archive = |files: &[(String, Vec<u8>)]| {
        if !archive_required && with_zip_entry(ZIP_END, files[0].1.len() as u64, &files[0].0).is_none() {
            return Err(TOO_LARGE.to_owned());
        }
        let bytes = zip::stored(files).ok_or("too much for one ZIP archive")?;
        desktop.save_file(&format!("attachments-{id}.zip"), &bytes).map_err(|status| format!("could not save: {status}"))
    };
    let saved = match files.as_slice() {
        // A name the host will not save as, such as a program's, goes in
        // an archive instead.
        [(name, bytes)] => match desktop.save_file(name, bytes) {
            Err(INVALID_ARGUMENT) => archive(&files)?,
            saved => saved.map_err(|status| format!("could not save: {status}"))?,
        },
        _ => archive(&files)?,
    };
    Ok(if !saved {
        "saved nothing: no place was chosen".into()
    } else if got == all {
        format!("saved {all} of a message's attachments")
    } else {
        format!("saved {got} of a message's {all} attachments")
    })
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    match download(host, click.target) {
        Ok(line) => host.log(LogLevel::INFO, &line),
        Err(line) => host.log(LogLevel::WARN, &line),
    }
}

struct DownloadAllAttachments {
    host: Host,
    menus: Menus,
}

impl Plugin for DownloadAllAttachments {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("DownloadAllAttachments", "Save all of a message's attachments at once.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Download All Attachments",
            subtitle: "On a message with attachments: one file is saved as itself, several in a ZIP archive",
        }])?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem {
            menu: MENU_MESSAGE,
            id: ITEM,
            label: "Download All Attachments",
            flags: MENU_ITEM_NEEDS_ATTACHMENT,
            icon: MENU_ICON_NONE,
        }])
    }
}

export_plugin! {
    type: DownloadAllAttachments,
    id: "protonncord.download-all-attachments",
    name: "DownloadAllAttachments",
    version: "0.1.0",
    capabilities: ["menus", "messaging", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_budget_counts_headers_and_utf8_names() {
        let limit = MAX_SAVE - ZIP_END - 76 - 4;
        assert_eq!(with_zip_entry(ZIP_END, limit, "é"), Some(MAX_SAVE));
        assert_eq!(with_zip_entry(ZIP_END, limit + 1, "é"), None);
        assert_eq!(with_zip_entry(MAX_SAVE, 0, "é"), None);
    }

    #[test]
    fn names_are_unique_and_windows_can_use_them() {
        assert_eq!(
            unique_names(&["a.png", "A.png", "a.png", "b", "b", "x:y?.txt", "", ".env"]),
            ["a.png", "A_1.png", "a_2.png", "b", "b_1", "x_y_.txt", "attachment", ".env"]
        );
    }
}
