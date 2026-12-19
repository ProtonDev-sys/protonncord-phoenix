//! Files: an attachment brought to this computer, and files of this
//! computer sent with a message. The only requests this program makes
//! itself; neither carries the account's token.

use super::{given, number, one_message};
use crate::{
    bridge::{Context, Files},
    json::items,
    shape, time,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use url::Url;

/// The largest file brought down or sent up.
pub(super) const MAX_FILE: u64 = 100 * 1024 * 1024;
/// Discord's own file servers: nothing is downloaded from anywhere else.
const DISCORD_FILES: [&str; 2] = ["cdn.discordapp.com", "media.discordapp.net"];

/// A name a downloaded file can safely have: letters, digits, `_`, `-`
/// and single dots, at most the last 120 characters.
fn safe_name(name: &str) -> String {
    let mut safe = String::with_capacity(name.len());
    let mut replaced = false;
    for letter in name.chars() {
        if letter.is_ascii_alphanumeric() || matches!(letter, '_' | '-' | '.') {
            safe.push(letter);
            replaced = false;
        } else if !replaced {
            safe.push('_');
            replaced = true;
        }
    }
    // Dots in a row would name a folder above.
    let mut single = String::with_capacity(safe.len());
    let mut rest = safe.as_str();
    while let Some(at) = rest.find("..") {
        single.push_str(&rest[..at]);
        single.push('_');
        rest = rest[at..].trim_start_matches('.');
    }
    single.push_str(rest);
    if single.is_empty() {
        return "file".to_owned();
    }
    single[single.len().saturating_sub(120)..].to_owned()
}

/// Downloads `url` into the plugin's `downloads` folder under `name`:
/// where it is, how large, and what kind of file the server said it is.
pub(super) fn download(context: &Context, url: &str, name: Option<&str>) -> Result<Value, String> {
    let parsed = Url::parse(url).map_err(|_| "That is not a link.")?;
    if parsed.scheme() != "https" || !parsed.host_str().is_some_and(|host| DISCORD_FILES.contains(&host)) || parsed.port().is_some() {
        return Err("Only files on Discord's own servers (cdn.discordapp.com, media.discordapp.net) are downloaded.".to_owned());
    }
    let answer = context.web.get(&parsed, MAX_FILE as usize)?;
    if !(200..300).contains(&answer.status) {
        return Err(format!(
            "Discord's file server refused (HTTP {}). A link from an old message has expired: read the message again for a fresh one.",
            answer.status
        ));
    }
    let folder = context.folder.join("downloads");
    fs::create_dir_all(&folder).map_err(|error| format!("The downloads folder cannot be made ({error})."))?;
    let last = parsed.path_segments().and_then(|mut parts| parts.next_back()).unwrap_or_default();
    let safe = safe_name(name.filter(|name| !name.is_empty()).unwrap_or(last));
    let path = folder.join(format!("{}-{:06x}-{safe}", time::now(), time::random() & 0xff_ffff));
    fs::write(&path, &answer.bytes).map_err(|error| format!("The file cannot be saved ({error})."))?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "size": answer.bytes.len(),
        "content_type": answer.content_type.unwrap_or_else(|| "application/octet-stream".to_owned()),
    }))
}

/// The file of this computer at `path`, if this program may send it: any,
/// or for an agent not let at the files of this computer only one it
/// downloaded itself.
pub(super) fn sendable(context: &Context, path: &str) -> Result<PathBuf, String> {
    if context.files == Files::Any {
        return Ok(PathBuf::from(path));
    }
    let file = Path::new(path).canonicalize().map_err(|_| format!("There is no file at {path}."))?;
    let downloads = context.folder.join("downloads").canonicalize().ok();
    if downloads.is_some_and(|downloads| file.starts_with(downloads)) {
        return Ok(file);
    }
    Err("Only a file downloaded with discord_download_attachment can be sent here: the user has not let this agent at the files of this computer.".to_owned())
}

/// Uploads files of this computer for a message in `channel`; returns the
/// message's `attachments`.
pub(super) fn upload(context: &Context, channel: &str, files: &[String], spoiler: bool) -> Result<Value, String> {
    if files.len() > 10 {
        return Err("A message takes at most 10 files.".to_owned());
    }
    let mut read = Vec::with_capacity(files.len());
    for path in files {
        let file = sendable(context, path)?;
        let info = fs::metadata(&file).ok().filter(fs::Metadata::is_file).ok_or_else(|| format!("There is no file at {path}."))?;
        if info.len() > MAX_FILE {
            return Err(format!("{path} is {} bytes; at most {MAX_FILE} are uploaded.", info.len()));
        }
        let name = Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "file".to_owned());
        let bytes = fs::read(&file).map_err(|error| format!("{path} cannot be read ({error})."))?;
        read.push((format!("{}{name}", if spoiler { "SPOILER_" } else { "" }), bytes));
    }
    let asked: Vec<Value> =
        read.iter().enumerate().map(|(index, (name, bytes))| json!({ "filename": name, "file_size": bytes.len(), "id": index.to_string() })).collect();
    let slots = context.discord("POST", &format!("/channels/{channel}/attachments"), &[], Some(json!({ "files": asked })))?;
    let slots = items(&slots["attachments"]);
    if slots.len() != read.len() {
        return Err("Discord did not say where to upload every file.".to_owned());
    }
    let mut attachments = Vec::with_capacity(read.len());
    for (index, ((name, bytes), slot)) in read.iter().zip(slots).enumerate() {
        let to = slot["upload_url"].as_str().and_then(|url| Url::parse(url).ok()).ok_or("Discord did not say where to upload a file.")?;
        let status = context.web.put(&to, bytes)?;
        if !(200..300).contains(&status) {
            return Err(format!("Discord's file server refused {name} (HTTP {status})."));
        }
        attachments.push(json!({ "id": index.to_string(), "filename": name, "uploaded_filename": slot["upload_filename"] }));
    }
    Ok(Value::Array(attachments))
}

/// The attachment `discord_download_attachment` was asked for.
pub(super) struct Wanted {
    pub url: String,
    pub filename: Option<String>,
    /// The attachment as read from its message; nothing for a bare link.
    pub attachment: Value,
}

pub(super) fn resolve_attachment(context: &Context, args: &Value) -> Result<Wanted, String> {
    if let Some(url) = given(args, "url") {
        return Ok(Wanted { url: url.to_owned(), filename: given(args, "filename").map(str::to_owned), attachment: Value::Null });
    }
    let (Some(channel), Some(message)) = (given(args, "channel_id"), given(args, "message_id")) else {
        return Err("Give url, or channel_id and message_id.".to_owned());
    };
    let message = one_message(context, channel, message)?;
    // A forwarded message's files are those of the message forwarded.
    let forwarded = items(&message["message_snapshots"]).iter().flat_map(|snapshot| items(&snapshot["message"]["attachments"]));
    let files: Vec<&Value> = items(&message["attachments"]).iter().chain(forwarded).collect();
    let file = match given(args, "attachment_id") {
        Some(id) => files.iter().find(|file| file["id"] == id),
        None => files.get(number(args, "index").unwrap_or(0) as usize),
    };
    let Some(file) = file else {
        return Err(format!("That message has {} attachment(s) and not the one asked for.", files.len()));
    };
    Ok(Wanted {
        url: file["url"].as_str().unwrap_or_default().to_owned(),
        filename: file["filename"].as_str().map(str::to_owned),
        attachment: shape::attachment(file),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_downloaded_file_gets_a_name_that_stays_in_its_folder() {
        assert_eq!(safe_name("photo.png"), "photo.png");
        assert_eq!(safe_name("../../secret.txt"), "____secret.txt");
        assert_eq!(safe_name("a b\\c:d.png"), "a_b_c_d.png");
        assert_eq!(safe_name("caf\u{e9} \u{2603}.jpg"), "caf_.jpg");
        assert_eq!(safe_name("a...b"), "a_b");
        assert_eq!(safe_name(""), "file");
        assert_eq!(safe_name(&"x".repeat(300)).len(), 120);
        assert!(safe_name(&format!("{}.png", "x".repeat(300))).ends_with(".png"));
    }
}
