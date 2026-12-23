//! GuildPickerDumper: Equicord's plugin of the same name for Phoenix. A
//! server's menu gets Download Emojis and Stickers. It downloads the
//! server's own emojis and stickers from Discord's CDN, a few at a time, and
//! asks where to save them, in one ZIP archive with `emojis` and `stickers`
//! folders. What could not be downloaded is listed there, with its link.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_GUILD, MENU_ICON_NONE, MenuClick, MenuItem, Menus, Plugin, Request, Status,
    export_plugin,
};
use protonncord_plugin_kit::{clicked_id, fetch, snowflake, zip::Archive};
use serde_json::Value;
use std::collections::HashSet;

const DESCRIPTION: &str = "Save a server's own emojis and stickers, from its menu, in one ZIP archive.";
const ITEM: &str = "download-expressions";
/// The most bytes of one emoji or sticker.
const MAX_ONE: usize = 8 << 20;
/// The most the host saves at once.
const MAX_SAVE: u64 = 192 << 20;
/// What names those that are not in the archive, and the room kept for it.
const LEFT_OUT: &str = "Not downloaded.txt";
const LEFT_OUT_ROOM: u64 = 1 << 20;

/// What to download, and its name in the archive without the extension.
#[derive(Debug, PartialEq, Eq)]
struct Download {
    folder: &'static str,
    name: String,
    url: String,
    extension: &'static str,
}

/// The emojis and stickers in the host's answer, as downloads. Lottie
/// stickers (format 3) are Discord's own, never a server's, and are left
/// out.
fn downloads(json: &str) -> Vec<Download> {
    let Ok(server) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let id = |item: &Value| Some(snowflake(&item["id"])).filter(|&id| id != 0);
    let name = |item: &Value| item["name"].as_str().unwrap_or_default().to_owned();
    let emojis = server["emojis"].as_array().into_iter().flatten().filter_map(|emoji| {
        let id = id(emoji)?;
        let extension = if emoji["animated"].as_bool() == Some(true) { "gif" } else { "png" };
        Some(Download { folder: "emojis", name: name(emoji), url: format!("https://cdn.discordapp.com/emojis/{id}.{extension}"), extension })
    });
    let stickers = server["stickers"].as_array().into_iter().flatten().filter_map(|sticker| {
        let id = id(sticker)?;
        let extension = match sticker["format_type"].as_u64() {
            Some(1 | 2) => "png",
            Some(4) => "gif",
            _ => return None,
        };
        Some(Download { folder: "stickers", name: name(sticker), url: format!("https://media.discordapp.net/stickers/{id}.{extension}"), extension })
    });
    emojis.chain(stickers).collect()
}

impl Download {
    /// The same picture where the CDN gives no GIF of it: emojis animated in
    /// WebP or AVIF have none.
    fn as_webp(&self) -> Option<Self> {
        let picture = self.url.strip_suffix(".gif").filter(|_| self.folder == "emojis")?;
        Some(Self { folder: self.folder, name: self.name.clone(), url: format!("{picture}.webp?animated=true"), extension: "webp" })
    }
}

/// `folder/name.extension`, cleaned of what Windows does not allow and
/// made unique, ignoring case.
fn file_name(download: &Download, extension: &str, used: &mut HashSet<String>) -> String {
    let clean: String = download
        .name
        .chars()
        .map(|character| if r#"<>:"/\|?*"#.contains(character) || character.is_control() { '_' } else { character })
        .take(64)
        .collect();
    let base = if clean.trim_matches(['.', ' ']).is_empty() { "unnamed".to_owned() } else { clean };
    let folder = download.folder;
    let mut name = format!("{folder}/{base}.{extension}");
    let mut again = 1;
    while !used.insert(name.to_lowercase()) {
        name = format!("{folder}/{base}_{again}.{extension}");
        again += 1;
    }
    name
}

fn dump(host: Host, guild: u64) -> Result<String, String> {
    let expressions = host.expressions().map_err(|status| format!("cannot read the server's emojis: {status}"))?;
    let json = expressions.server(guild).map_err(|status| format!("could not read the server's emojis and stickers: {status}"))?;
    let list = downloads(&json);
    if list.is_empty() {
        return Ok("that server has no emojis or stickers of its own to save".into());
    }
    let net = host.net().map_err(|status| format!("cannot download: {status}"))?;
    let one = |download: &Download| match net.request(&Request { max_response: MAX_ONE, ..Request::get(&download.url) }) {
        Ok((200, bytes)) => Ok(bytes),
        Ok((code, _)) => Err(format!("one of the server's {} answered HTTP {code}", download.folder)),
        Err(status) => Err(format!("could not download one of the server's {}: {status}", download.folder)),
    };
    let get = |download: &Download| {
        one(download).map(|bytes| (download.extension, bytes)).or_else(|why| {
            let webp = download.as_webp().ok_or(why.clone())?;
            one(&webp).map(|bytes| (webp.extension, bytes)).map_err(|_| why)
        })
    };
    let (mut archive, mut used, mut left) = (Archive::default(), HashSet::new(), String::new());
    let (mut emojis, mut stickers) = (0, 0);
    fetch::in_order(&list, get, |at, got| {
        let download = &list[at];
        let saved = match got {
            Some(Ok((extension, bytes))) => {
                let name = file_name(download, extension, &mut used);
                archive.size_with(&name, bytes.len() as u64) <= MAX_SAVE - LEFT_OUT_ROOM && archive.add(&name, &bytes)
            }
            Some(Err(why)) => {
                host.log(LogLevel::WARN, &why);
                false
            }
            None => false,
        };
        match download.folder {
            _ if !saved => left.push_str(&format!("{}\r\n{}\r\n\r\n", download.name, download.url)),
            "emojis" => emojis += 1,
            _ => stickers += 1,
        }
        true
    });
    if archive.files() == 0 {
        return Err("could not download any of the server's emojis or stickers".into());
    }
    if !left.is_empty() {
        archive.add(LEFT_OUT, left.as_bytes());
    }
    let archive = archive.finish().ok_or("too much for one ZIP archive")?;
    let desktop = host.desktop().map_err(|status| format!("could not save: {status}"))?;
    if !desktop.save_file(&format!("server-{guild}-emojis.zip"), &archive).map_err(|status| format!("could not save: {status}"))? {
        return Ok("saved nothing: no place was chosen".into());
    }
    Ok(format!("saved {emojis} of a server's emojis and {stickers} of its stickers"))
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    if click.item != ITEM {
        return;
    }
    let Some(guild) = clicked_id(click.target, "guild") else { return };
    match dump(host, guild) {
        Ok(line) => host.log(LogLevel::INFO, &line),
        Err(line) => host.log(LogLevel::WARN, &line),
    }
}

struct GuildPickerDumper {
    host: Host,
    menus: Menus,
}

impl Plugin for GuildPickerDumper {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("GuildPickerDumper", DESCRIPTION)?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.menus.set_items(&[MenuItem {
            menu: MENU_GUILD,
            id: ITEM,
            label: "Download Emojis and Stickers",
            flags: 0,
            icon: MENU_ICON_NONE,
        }])
    }
}

export_plugin! {
    type: GuildPickerDumper,
    id: "protonncord.guild-picker-dumper",
    name: "GuildPickerDumper",
    version: "0.1.0",
    capabilities: ["menus", "expressions", "net", "desktop", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_emojis_and_stickers_from_the_cdn() {
        let list = downloads(
            r#"{"emojis":[{"id":"11","name":"wave","animated":false},{"id":"12","name":"spin","animated":true},{"id":"x","name":"bad"}],
                "stickers":[{"id":"21","name":"Hi","format_type":1},{"id":"22","name":"Dance","format_type":4},{"id":"23","name":"Lottie","format_type":3}]}"#,
        );
        let urls: Vec<&str> = list.iter().map(|download| download.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://cdn.discordapp.com/emojis/11.png",
                "https://cdn.discordapp.com/emojis/12.gif",
                "https://media.discordapp.net/stickers/21.png",
                "https://media.discordapp.net/stickers/22.gif",
            ]
        );
        assert_eq!(list[1].as_webp().unwrap().url, "https://cdn.discordapp.com/emojis/12.webp?animated=true");
        assert!(list[0].as_webp().is_none() && list[3].as_webp().is_none());
        assert!(downloads("{}").is_empty());
        assert!(downloads("nope").is_empty());
    }

    #[test]
    fn names_are_unique_and_windows_can_use_them() {
        let mut used = HashSet::new();
        let emoji = |name: &str| Download { folder: "emojis", name: name.into(), url: String::new(), extension: "png" };
        let names: Vec<String> = ["wave", "Wave", "a:b", ""].iter().map(|name| file_name(&emoji(name), "png", &mut used)).collect();
        assert_eq!(names, ["emojis/wave.png", "emojis/Wave_1.png", "emojis/a_b.png", "emojis/unnamed.png"]);
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        assert_eq!(manifest["capabilities"], serde_json::json!(["menus", "expressions", "net", "desktop", "settings"]));
    }
}
