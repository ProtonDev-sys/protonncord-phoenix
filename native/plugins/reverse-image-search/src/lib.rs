//! ReverseImageSearch: Vencord's plugin of the same name for Phoenix. An
//! image's menu gets an item that opens a reverse image search for it in
//! the browser. Google is on at first; the settings page turns on the other
//! engines Vencord has, each with an item of its own.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_SEARCH, MENU_MEDIA, MenuClick, MenuItem, Menus, PcStr, Plugin, Settings, SettingsItem,
    Status, export_plugin,
};
use protonncord_plugin_kit::clicked_media;
use std::{
    ffi::c_void,
    sync::{Mutex, PoisonError},
};

const NAMESPACE: &str = "settings";

/// Each engine: the ID of its switch and item, its name, and the link the
/// image's link is added to.
const ENGINES: [(&str, &str, &str); 7] = [
    ("google", "Google", "https://lens.google.com/uploadbyurl?url="),
    ("yandex", "Yandex", "https://yandex.com/images/search?rpt=imageview&url="),
    ("saucenao", "SauceNAO", "https://saucenao.com/search.php?url="),
    ("iqdb", "IQDB", "https://iqdb.org/?url="),
    ("bing", "Bing", "https://www.bing.com/images/search?view=detailv2&iss=sbi&q=imgurl:"),
    ("tineye", "TinEye", "https://www.tineye.com/search?url="),
    ("imgops", "ImgOps", "https://imgops.com/start?url="),
];

/// `text` as JavaScript's `encodeURIComponent` writes it.
fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The search for the image at `image` on the engine with this ID.
fn search_link(engine: &str, image: &str) -> Option<String> {
    let (_, _, prefix) = ENGINES.iter().find(|(id, ..)| *id == engine)?;
    Some(format!("{prefix}{}", encode_component(image)))
}

/// The items for the engines that are on: "Search Image" when there is one,
/// "Search on <engine>" for each when there are more.
fn items(enabled: &[bool; ENGINES.len()]) -> Vec<(String, String)> {
    let on: Vec<_> = ENGINES.iter().zip(enabled).filter(|(_, on)| **on).map(|(engine, _)| engine).collect();
    on.iter()
        .map(|(id, name, _)| {
            let label = if on.len() == 1 { "Search Image".to_owned() } else { format!("Search on {name}") };
            (format!("search-{id}"), label)
        })
        .collect()
}

struct ReverseImageSearch {
    host: Host,
    settings: Settings,
    menus: Menus,
    enabled: Mutex<[bool; ENGINES.len()]>,
}

impl ReverseImageSearch {
    fn publish(&self, enabled: &[bool; ENGINES.len()]) -> Result<(), Status> {
        let mut rows = vec![SettingsItem::Section { title: "Search engines", subtitle: "Each one on has an item on an image's menu" }];
        rows.extend(ENGINES.iter().zip(enabled).map(|((id, name, _), on)| SettingsItem::Switch {
            id,
            title: name,
            subtitle: "",
            checked: *on,
        }));
        self.settings.set_items(&rows)?;
        let items = items(enabled);
        let menu: Vec<MenuItem<'_>> = items
            .iter()
            .map(|(id, label)| MenuItem { menu: MENU_MEDIA, id, label, flags: 0, icon: MENU_ICON_SEARCH })
            .collect();
        self.menus.set_items(&menu)
    }

    fn toggle(&self, engine: &str, on: bool) {
        let Some(index) = ENGINES.iter().position(|(id, ..)| *id == engine) else { return };
        let mut enabled = self.enabled.lock().unwrap_or_else(PoisonError::into_inner);
        enabled[index] = on;
        let saved = self.host.storage().and_then(|storage| {
            let mut tx = storage.begin_write(NAMESPACE)?;
            tx.put(b"engines", enabled.map(u8::from))?;
            tx.commit()
        });
        if let Err(status) = saved {
            self.host.log(LogLevel::WARN, &format!("could not save the engines: {status}"));
        }
        let _ = self.publish(&enabled);
    }
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    let Some(engine) = click.item.strip_prefix("search-") else { return };
    let Some(media) = clicked_media(click.target) else {
        host.log(LogLevel::WARN, "the click came without an image");
        return;
    };
    if media.content_type.as_deref().is_some_and(|kind| !kind.starts_with("image/")) {
        host.log(LogLevel::INFO, "that is not an image; nothing was searched");
        return;
    }
    let Some(link) = search_link(engine, &media.url) else { return };
    match host.desktop().and_then(|desktop| desktop.open_link(&link)) {
        Ok(()) => host.log(LogLevel::INFO, &format!("searched for an image on {engine}")),
        Err(status) => host.log(LogLevel::WARN, &format!("could not open the search: {status}")),
    }
}

impl Plugin for ReverseImageSearch {
    fn new(host: Host) -> Result<Self, Status> {
        let stored = host.storage()?.begin_read(NAMESPACE)?.get(b"engines")?;
        let mut enabled = [false; ENGINES.len()];
        match stored.as_deref() {
            Some(bytes) if bytes.len() == ENGINES.len() => {
                for (on, byte) in enabled.iter_mut().zip(bytes) {
                    *on = *byte != 0;
                }
            }
            _ => enabled[0] = true,
        }
        Ok(Self { host, settings: host.settings()?, menus: host.menus()?, enabled: Mutex::new(enabled) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.settings.publish_page("ReverseImageSearch", "Search for an image from its menu.")?;
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_action), (self as *mut Self).cast())? };
        let enabled = *self.enabled.lock().unwrap_or_else(PoisonError::into_inner);
        self.publish(&enabled)
    }
}

unsafe extern "C" fn on_action(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<ReverseImageSearch>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.toggle(id, value != 0);
        }
    });
}

export_plugin! {
    type: ReverseImageSearch,
    id: "protonncord.reverse-image-search",
    name: "ReverseImageSearch",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_link_is_encoded_as_the_browser_would() {
        let image = "https://cdn.discordapp.com/attachments/1/2/a b.png?ex=1&is=2";
        assert_eq!(
            search_link("google", image).unwrap(),
            "https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fcdn.discordapp.com%2Fattachments%2F1%2F2%2Fa%20b.png%3Fex%3D1%26is%3D2"
        );
        assert!(search_link("bing", "x").unwrap().ends_with("imgurl:x"));
        assert_eq!(search_link("altavista", image), None);
        assert_eq!(encode_component("é!*"), "%C3%A9!*");
    }

    #[test]
    fn one_engine_is_one_item_and_more_name_theirs() {
        let mut enabled = [false; ENGINES.len()];
        enabled[0] = true;
        assert_eq!(items(&enabled), [("search-google".to_owned(), "Search Image".to_owned())]);
        enabled[1] = true;
        let labels: Vec<String> = items(&enabled).into_iter().map(|(_, label)| label).collect();
        assert_eq!(labels, ["Search on Google", "Search on Yandex"]);
        assert!(items(&[false; ENGINES.len()]).is_empty());
    }
}
