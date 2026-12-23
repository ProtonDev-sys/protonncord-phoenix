//! CopyFileContents: a message with a text file gets Copy File Contents,
//! which downloads the file from Discord's CDN and copies its text. With
//! more than one, each goes under its name.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_COPY, MENU_ITEM_NEEDS_ATTACHMENT, MENU_MESSAGE, MenuClick, MenuItem, Menus, Plugin,
    Status, export_plugin,
};
use protonncord_plugin_kit::{Attachment, clicked_attachments, clicked_message, id_field};

const ITEM: &str = "copy-file-contents";
/// The most text copied, which is also the most the host puts on the
/// clipboard.
const MAX_BYTES: u64 = 1024 * 1024;
/// What Windows-1252 has where Unicode has control characters: 0x80 on.
const WINDOWS_1252: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

/// The file's text: UTF-8, UTF-16 with its byte order mark, as Windows
/// PowerShell writes logs, or else Windows' old Western encoding. `None`
/// for what is no text. A byte order mark is left out.
fn text(bytes: &[u8]) -> Option<String> {
    let units = |read: fn([u8; 2]) -> u16| {
        let units = bytes[2..].as_chunks::<2>().0.iter().map(|&pair| read(pair));
        char::decode_utf16(units).collect::<Result<String, _>>().ok()
    };
    match bytes {
        [0xff, 0xfe, ..] => units(u16::from_le_bytes),
        [0xfe, 0xff, ..] => units(u16::from_be_bytes),
        _ if bytes.contains(&0) => None,
        _ => Some(match std::str::from_utf8(bytes) {
            Ok(text) => text.strip_prefix('\u{feff}').unwrap_or(text).to_owned(),
            Err(_) => bytes
                .iter()
                .map(|&byte| match byte {
                    0x80..=0x9f => WINDOWS_1252.chars().nth(usize::from(byte - 0x80)).unwrap_or('\u{fffd}'),
                    _ => char::from(byte),
                })
                .collect(),
        }),
    }
}

/// What is copied of the files, by name: the text of one, or each text
/// under its name.
fn joined(files: Vec<(&str, String)>) -> String {
    match <[_; 1]>::try_from(files) {
        Ok([(_, text)]) => text,
        Err(files) => {
            let files: Vec<String> = files.iter().map(|(name, text)| format!("{name}\n\n{}\n", text.trim_end())).collect();
            files.join("\n")
        }
    }
}

fn copy(host: Host, target: &str) -> Result<String, String> {
    let channel = clicked_message(target).and_then(|message| id_field(&message, "channel_id")).ok_or("no message")?;
    let attachments = clicked_attachments(target);
    let mut wanted: Vec<&Attachment> = attachments.iter().filter(|attachment| attachment.is_text()).collect();
    if wanted.is_empty() {
        return Err("that message has no text file".into());
    }
    // One too large leaves room for those after it.
    let mut room = MAX_BYTES;
    wanted.retain(|file| {
        let fits = file.size <= room;
        room -= if fits { file.size } else { 0 };
        fits
    });
    if wanted.is_empty() {
        return Err("that message's text files are larger than 1 MB".into());
    }
    let messaging = host.messaging().map_err(|status| format!("cannot download: {status}"))?;
    let mut files = Vec::new();
    for file in wanted {
        match messaging.download_attachment(channel, file.id, &file.url, MAX_BYTES as usize) {
            Ok(bytes) => match text(&bytes) {
                Some(text) => files.push((file.filename.as_str(), text)),
                None => host.log(LogLevel::WARN, "one of the files is not text"),
            },
            Err(status) => host.log(LogLevel::WARN, &format!("could not download one of the files: {status}")),
        }
    }
    let count = files.len();
    if count == 0 {
        return Err("copied nothing: none of the text files could be read".into());
    }
    let text = joined(files);
    host.desktop()
        .and_then(|desktop| desktop.set_clipboard_text(&text))
        .map_err(|status| format!("could not copy the text: {status}"))?;
    let of = if count == 1 { "a file".to_owned() } else { format!("{count} files") };
    Ok(format!("copied the contents of {of}, {} bytes", text.len()))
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
    fn text_is_read_however_windows_wrote_it() {
        assert_eq!(text("héllo".as_bytes()).as_deref(), Some("héllo"));
        assert_eq!(text(b"\xef\xbb\xbfhello").as_deref(), Some("hello"));
        assert_eq!(text(b"\xff\xfeh\0i\0").as_deref(), Some("hi"));
        assert_eq!(text(b"\xfe\xff\0h\0i").as_deref(), Some("hi"));
        assert_eq!(text(b"caf\xe9 \x80 \x92").as_deref(), Some("café € ’"));
        assert_eq!(WINDOWS_1252.chars().count(), 32);
        assert_eq!(text(b"MZ\0\x90"), None);
        assert_eq!(text(b"").as_deref(), Some(""));
    }

    #[test]
    fn one_file_is_copied_as_it_is_and_more_under_their_names() {
        assert_eq!(joined(vec![("a.txt", "one\n".into())]), "one\n");
        assert_eq!(joined(vec![("a.txt", "one\n".into()), ("b.txt", "two".into())]), "a.txt\n\none\n\nb.txt\n\ntwo\n");
    }
}
