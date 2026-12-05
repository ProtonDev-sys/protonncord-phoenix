//! GuildPickerDumper: Equicord's plugin of the same name for Phoenix. A
//! server's menu gets Download Emojis and Stickers. It downloads the
//! server's own emojis and stickers from Discord's CDN and asks where to
//! save them, in one ZIP archive with `emojis` and `stickers` folders.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_GUILD, MENU_ICON_NONE, MenuClick, MenuItem, Menus, Plugin, Request, SettingsItem, Status,
    export_plugin,
};
use protonncord_plugin_kit::{clicked_id, zip};
use serde_json::Value;
use std::collections::HashSet;

const DESCRIPTION: &str = "Save a server's own emojis and stickers, from its menu, in one ZIP archive.";
const ITEM: &str = "download-expressions";
/// The most bytes of one emoji or sticker.
const MAX_ONE: usize = 8 << 20;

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
    let id = |item: &Value| item["id"].as_str().filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).map(str::to_owned);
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

/// `folder/name.extension`, cleaned of what Windows does not allow and
/// made unique, ignoring case.
fn file_name(download: &Download, used: &mut HashSet<String>) -> String {
    let clean: String = download
        .name
        .chars()
        .map(|character| if r#"<>:"/\|?*"#.contains(character) || character.is_control() { '_' } else { character })
        .take(64)
        .collect();
    let base = if clean.trim_matches(['.', ' ']).is_empty() { "unnamed".to_owned() } else { clean };
    let (folder, extension) = (download.folder, download.extension);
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
    let (mut files, mut used) = (Vec::new(), HashSet::new());
    for download in &list {
        let request = Request { max_response: MAX_ONE, ..Request::get(&download.url) };
        match net.request(&request) {
            Ok((200, bytes)) => files.push((file_name(download, &mut used), bytes)),
            Ok((code, _)) => host.log(LogLevel::WARN, &format!("one of the server's {} answered HTTP {code}", download.folder)),
            Err(status) => host.log(LogLevel::WARN, &format!("could not download one of the server's {}: {status}", download.folder)),
        }
    }
    if files.is_empty() {
        return Err("could not download any of the server's emojis or stickers".into());
    }
    let count = |folder: &str| files.iter().filter(|(name, _)| name.starts_with(folder)).count();
    let (emojis, stickers) = (count("emojis/"), count("stickers/"));
    let archive = zip::stored(&files).ok_or("too much for one ZIP archive")?;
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
        settings.set_items(&[SettingsItem::Text {
            title: "Download Emojis and Stickers",
            subtitle: "On a server's menu: emojis and stickers go in folders of their own",
        }])?;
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
        assert!(downloads("{}").is_empty());
        assert!(downloads("nope").is_empty());
    }

    #[test]
    fn names_are_unique_and_windows_can_use_them() {
        let mut used = HashSet::new();
        let emoji = |name: &str| Download { folder: "emojis", name: name.into(), url: String::new(), extension: "png" };
        let names: Vec<String> = ["wave", "Wave", "a:b", ""].iter().map(|name| file_name(&emoji(name), &mut used)).collect();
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
