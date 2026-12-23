//! DownloadAllAttachments: a message with attachments gets Download All
//! Attachments. It downloads them from Discord's CDN, a few at a time, and
//! asks where to save them: one file as itself, several in one ZIP archive.
//! What did not fit in it or could not be downloaded is listed there, with
//! its link.

use protoncord_phoenix_api::{
    Host, INVALID_ARGUMENT, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_ATTACHMENT, MENU_MESSAGE, MenuClick, MenuItem, Menus, Plugin,
    Status, export_plugin,
};
use protonncord_plugin_kit::{Attachment, clicked_attachments, clicked_message, fetch, id_field, zip::{self, Archive}};
use std::collections::HashSet;

const ITEM: &str = "download-all-attachments";
/// The most the host's desktop_save_file saves at once.
const MAX_SAVE: u64 = 192 << 20;
/// What names the files that are not in the archive, and the room kept for
/// it: a message has ten attachments at most.
const LEFT_OUT: &str = "Not downloaded.txt";
const LEFT_OUT_ROOM: u64 = 64 << 10;

/// Which of the files, by size and name, go in one archive the host saves:
/// each that still fits, in their order.
fn fitting(files: &[(u64, &str)]) -> Vec<bool> {
    let mut left = MAX_SAVE - LEFT_OUT_ROOM - Archive::default().size();
    files
        .iter()
        .map(|&(size, name)| {
            let rest = left.checked_sub(zip::room(name, size));
            left = rest.unwrap_or(left);
            rest.is_some()
        })
        .collect()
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
    let messaging = host.messaging().map_err(|status| format!("cannot download: {status}"))?;
    let desktop = host.desktop().map_err(|status| format!("could not save: {status}"))?;
    let get = |attachment: &Attachment| {
        // Discord's size may be a little off; allow some room.
        let most = attachment.size.saturating_add(1 << 20).min(MAX_SAVE) as usize;
        messaging.download_attachment(channel, attachment.id, &attachment.url, most)
    };
    let failed = |status: Status| format!("could not save: {status}");
    let names: Vec<&str> = [LEFT_OUT].into_iter().chain(attachments.iter().map(|attachment| attachment.filename.as_str())).collect();
    let names = &unique_names(&names)[1..];
    let archive_name = format!("attachments-{id}.zip");
    let all = attachments.len();
    let (got, saved) = match attachments.as_slice() {
        [] => return Err("that message has no attachment".into()),
        [only] => {
            if only.size > MAX_SAVE {
                return Err("the attachment is over the 192 MB that can be saved".into());
            }
            let bytes = get(only).map_err(|status| format!("could not download the attachment: {status}"))?;
            let saved = match desktop.save_file(&names[0], &bytes) {
                // A name the host will not save as, such as a program's,
                // goes in an archive instead.
                Err(INVALID_ARGUMENT) => {
                    let mut archive = Archive::default();
                    archive.add(&names[0], &bytes);
                    desktop.save_file(&archive_name, &archive.finish().ok_or("too much for one ZIP archive")?)
                }
                saved => saved,
            };
            (1, saved.map_err(failed)?)
        }
        _ => {
            let (got, bytes) = archive_of(host, &attachments, names, get)?;
            (got, desktop.save_file(&archive_name, &bytes).map_err(failed)?)
        }
    };
    Ok(if !saved {
        "saved nothing: no place was chosen".into()
    } else if got == all {
        format!("saved {all} of a message's attachments")
    } else {
        format!("saved {got} of a message's {all} attachments")
    })
}

/// One archive of the attachments, under `names`, and how many are in it.
fn archive_of(
    host: Host,
    attachments: &[Attachment],
    names: &[String],
    get: impl Fn(&Attachment) -> Result<Vec<u8>, Status> + Sync,
) -> Result<(usize, Vec<u8>), String> {
    const TOO_LARGE: &str = "too large for the archive";
    let sizes: Vec<(u64, &str)> = attachments.iter().zip(names).map(|(attachment, name)| (attachment.size, name.as_str())).collect();
    let (mut archive, mut wanted, mut left) = (Archive::default(), Vec::new(), Vec::new());
    for ((attachment, name), fits) in attachments.iter().zip(names).zip(fitting(&sizes)) {
        if fits {
            wanted.push((attachment, name));
        } else {
            left.push((attachment, TOO_LARGE));
        }
    }
    fetch::in_order(&wanted, |(attachment, _)| get(attachment), |at, bytes| {
        let (attachment, name) = wanted[at];
        match bytes {
            Some(Ok(bytes)) => {
                let fits = archive.size_with(name, bytes.len() as u64) <= MAX_SAVE - LEFT_OUT_ROOM;
                if !fits || !archive.add(name, &bytes) {
                    left.push((attachment, TOO_LARGE));
                }
            }
            failed => {
                if let Some(Err(status)) = failed {
                    host.log(LogLevel::WARN, &format!("could not download an attachment: {status}"));
                }
                left.push((attachment, "could not be downloaded"));
            }
        }
        true
    });
    let got = archive.files();
    if got == 0 {
        return Err("could not download any of the attachments".into());
    }
    if !left.is_empty() {
        archive.add(LEFT_OUT, left_out(&left).as_bytes());
    }
    Ok((got, archive.finish().ok_or("too much for one ZIP archive")?))
}

/// The text naming the attachments that are not in the archive.
fn left_out(left: &[(&Attachment, &str)]) -> String {
    left.iter().map(|(attachment, why)| format!("{} ({why})\r\n{}\r\n\r\n", attachment.filename, attachment.url)).collect()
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
    fn what_fits_goes_in_the_archive_and_the_rest_does_not() {
        assert_eq!(fitting(&[(MAX_SAVE / 2, "a"), (MAX_SAVE / 2, "b"), (1000, "c")]), [true, false, true]);
        assert_eq!(fitting(&[(u64::MAX, "a"), (0, "b")]), [false, true]);
        // To the byte, with the headers and names in UTF-8.
        let most = MAX_SAVE - LEFT_OUT_ROOM - Archive::default().size_with("é", 0);
        assert_eq!(fitting(&[(most, "é")]), [true]);
        assert_eq!(fitting(&[(most + 1, "é")]), [false]);
    }

    #[test]
    fn what_is_left_out_is_listed_with_its_link() {
        let attachment = Attachment {
            id: 1,
            filename: "film.mkv".into(),
            url: "https://cdn.discordapp.com/attachments/1/2/film.mkv".into(),
            content_type: None,
            size: 1,
        };
        assert_eq!(
            left_out(&[(&attachment, "too large for the archive")]),
            "film.mkv (too large for the archive)\r\nhttps://cdn.discordapp.com/attachments/1/2/film.mkv\r\n\r\n"
        );
    }

    #[test]
    fn names_are_unique_and_windows_can_use_them() {
        assert_eq!(
            unique_names(&["a.png", "A.png", "a.png", "b", "b", "x:y?.txt", "", ".env"]),
            ["a.png", "A_1.png", "a_2.png", "b", "b_1", "x_y_.txt", "attachment", ".env"]
        );
    }
}
