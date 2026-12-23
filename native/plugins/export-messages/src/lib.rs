//! ExportMessages: Equicord's plugin of the same name for Phoenix. Export
//! Message on a message's menu saves it as a text file, with the links of
//! what is attached to it, or as JSON, where the user chooses.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_TEXT, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status,
    export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_message, serde_json::Value};
use std::{ffi::c_void, sync::Arc};

const ITEM: &str = "export";

const OPTIONS: &[Opt] = &[
    // It was a switch, "As JSON", whose saved value still picks the format.
    Opt::choice("json", "Format", "", &["Text", "JSON"], "Text"),
];

/// `2026-12-05T02:52:13.123Z` as `2026-12-05 02:52:13 UTC`.
fn shown_time(timestamp: &str) -> String {
    match (timestamp.get(..10), timestamp.get(11..19)) {
        (Some(date), Some(time)) => format!("{date} {time} UTC"),
        _ => timestamp.to_owned(),
    }
}

/// The name its author is shown by: the display name, with the username
/// after it where they differ.
fn author_name(message: &Value) -> String {
    let author = &message["author"];
    let username = author["username"].as_str().unwrap_or("unknown");
    match author["global_name"].as_str().filter(|name| !name.is_empty() && *name != username) {
        Some(name) => format!("{name} ({username})"),
        None => username.to_owned(),
    }
}

/// The file's name and text for `message`, the menu's JSON for it.
fn export(message: &Value, json: bool) -> Option<(String, String)> {
    let id = message["id"].as_str()?;
    let timestamp = message["timestamp"].as_str().unwrap_or_default();
    let date = timestamp.get(..10).unwrap_or("undated");
    if json {
        let text = protonncord_plugin_kit::serde_json::to_string_pretty(message).ok()?;
        return Some((format!("message-{id}-{date}.json"), text));
    }
    let content = message["content"].as_str()?;
    let mut text = format!("[{}] {}: {content}\n", shown_time(timestamp), author_name(message));
    let listed = |key: &str| message[key].as_array().into_iter().flatten();
    for attachment in listed("attachments") {
        if let (Some(name), Some(url)) = (attachment["filename"].as_str(), attachment["url"].as_str()) {
            text.push_str(&format!("Attachment: {name} {url}\n"));
        }
    }
    for name in listed("stickers").filter_map(|sticker| sticker["name"].as_str()) {
        text.push_str(&format!("Sticker: {name}\n"));
    }
    Some((format!("message-{id}-{date}.txt"), text))
}

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    fn clicked(&self, click: &MenuClick<'_>) {
        if click.item != ITEM {
            return;
        }
        let Some(message) = clicked_message(click.target) else { return };
        let Some((name, text)) = export(&Value::Object(message), self.options.text("json") == "JSON") else {
            self.host.log(LogLevel::WARN, "the message has no text to export");
            return;
        };
        match self.host.desktop().and_then(|desktop| desktop.save_file(&name, text.as_bytes())) {
            Ok(true) => self.host.log(LogLevel::INFO, "exported a message"),
            Ok(false) => {}
            Err(status) => self.host.log(LogLevel::WARN, &format!("could not export the message: {status}")),
        }
    }
}

struct ExportMessages {
    shared: Arc<Shared>,
}

impl Plugin for ExportMessages {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let user = (&raw const self.shared).cast_mut().cast();
        let shared = &self.shared;
        shared.options.publish("ExportMessages", "Save a message to a file.")?;
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let menu = Arc::clone(shared);
        let menus = shared.host.menus()?;
        menus.set_handler(move |click| menu.clicked(click))?;
        menus.set_items(&[MenuItem {
            menu: MENU_MESSAGE,
            id: ITEM,
            label: "Export Message",
            flags: MENU_ITEM_NEEDS_TEXT,
            icon: MENU_ICON_NONE,
        }])
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: ExportMessages,
    id: "protonncord.export-messages",
    name: "ExportMessages",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use protonncord_plugin_kit::serde_json::json;

    fn message(global_name: Option<&str>) -> Value {
        json!({
            "id": "1300000000000000000",
            "channel_id": "2",
            "author": {"id": "3", "username": "ann", "global_name": global_name},
            "content": "hello **there**",
            "timestamp": "2026-12-05T02:52:13.123Z",
            "type": 0,
            "flags": 0,
        })
    }

    #[test]
    fn a_message_is_one_line_of_text() {
        let (name, text) = export(&message(Some("Ann")), false).unwrap();
        assert_eq!(name, "message-1300000000000000000-2026-12-05.txt");
        assert_eq!(text, "[2026-12-05 02:52:13 UTC] Ann (ann): hello **there**\n");
        let (_, text) = export(&message(None), false).unwrap();
        assert!(text.contains("] ann: hello"));
    }

    #[test]
    fn what_is_attached_is_listed_after_the_text() {
        let mut message = message(None);
        message["attachments"] = json!([{"id": "5", "filename": "a b.png", "url": "https://cdn.discordapp.com/a_b.png?ex=1"}, {"id": "6"}]);
        message["stickers"] = json!([{"id": "7", "name": "Wave"}]);
        let (_, text) = export(&message, false).unwrap();
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(lines, ["Attachment: a b.png https://cdn.discordapp.com/a_b.png?ex=1", "Sticker: Wave"]);
    }

    #[test]
    fn as_json_it_keeps_the_data() {
        let (name, text) = export(&message(Some("Ann")), true).unwrap();
        assert!(name.ends_with("2026-12-05.json"));
        let back: Value = protonncord_plugin_kit::serde_json::from_str(&text).unwrap();
        assert_eq!(back, message(Some("Ann")));
    }

    #[test]
    fn a_message_without_its_text_is_not_exported_as_text() {
        let mut hidden = message(None);
        hidden.as_object_mut().unwrap().remove("content");
        assert!(export(&hidden, false).is_none());
    }
}
