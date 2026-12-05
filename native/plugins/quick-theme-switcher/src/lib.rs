//! QuickThemeSwitcher: Vencord's plugin of the same name for Phoenix. A
//! button beside the message box lists the themes; choosing one switches
//! to it at once, as its switch on the Themes page does.

use protoncord_phoenix_api::{COMPOSER_EVENT_ID, COMPOSER_NEUTRAL, Host, PcStr, Plugin, SettingsItem, Status, export_plugin};
use protonncord_plugin_kit::serde_json::{self, Value};
use std::ffi::c_void;

/// The button ID for a theme; Discord's own colours have the empty ID.
const PREFIX: &str = "theme:";

/// A theme as the menu lists it.
#[derive(Debug, PartialEq)]
struct Entry {
    id: String,
    name: String,
    description: String,
    active: bool,
}

/// The menu's rows from `protoncord.theme`'s report: Discord's own colours
/// first, then each theme that can be used.
fn entries(report: &str) -> Vec<Entry> {
    let Ok(report) = serde_json::from_str::<Value>(report) else { return Vec::new() };
    let active = report["active"].as_str();
    let mut entries = vec![Entry {
        id: String::new(),
        name: "Discord".into(),
        description: "Discord's own colours".into(),
        active: active.is_none(),
    }];
    for theme in report["themes"].as_array().into_iter().flatten() {
        let (Some(id), Some(name)) = (theme["id"].as_str(), theme["name"].as_str()) else { continue };
        if theme["usable"].as_bool() != Some(true) {
            continue;
        }
        entries.push(Entry {
            id: id.into(),
            name: name.into(),
            description: theme["description"].as_str().unwrap_or_default().into(),
            active: active == Some(id),
        });
    }
    entries
}

struct QuickThemeSwitcher {
    host: Host,
}

impl QuickThemeSwitcher {
    /// Shows the themes in `channel`'s menu, the one in use marked.
    fn menu(&self, channel: u64) {
        let (Ok(settings), Ok(theme)) = (self.host.settings(), self.host.theme()) else { return };
        let entries = theme.read().map(|report| entries(&report)).unwrap_or_default();
        let ids: Vec<String> = entries.iter().map(|entry| format!("{PREFIX}{}", entry.id)).collect();
        let items: Vec<SettingsItem<'_>> = entries
            .iter()
            .zip(&ids)
            .map(|(entry, id)| SettingsItem::Button {
                id,
                title: &entry.name,
                subtitle: &entry.description,
                label: if entry.active { "In use" } else { "Use" },
            })
            .collect();
        let _ = settings.set_composer_menu(channel, "Themes", "Switch the look of Phoenix", &items);
    }

    fn event(&self, id: &str, channel: u64) {
        if id == COMPOSER_EVENT_ID {
            self.menu(channel);
        } else if let Some(theme) = id.strip_prefix(PREFIX) {
            if let Ok(api) = self.host.theme() {
                let _ = api.select(theme);
            }
            self.menu(channel);
        }
    }
}

impl Plugin for QuickThemeSwitcher {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        settings.publish_page("QuickThemeSwitcher", "A button beside the message box switches between your themes.")?;
        settings.set_items(&[SettingsItem::Text {
            title: "Themes",
            subtitle: "The palette button beside the message box lists Discord's colours and your themes",
        }])?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { settings.set_handler(Some(on_event), (self as *mut Self).cast())? };
        let _ = settings.set_composer_icon("PaintPalette");
        settings.set_composer(0, COMPOSER_NEUTRAL, "Themes")?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, channel: u64, _value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<QuickThemeSwitcher>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.event(id, channel);
        }
    });
}

export_plugin! {
    type: QuickThemeSwitcher,
    id: "protonncord.quick-theme-switcher",
    name: "QuickThemeSwitcher",
    version: "0.1.0",
    capabilities: ["theme", "settings"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_discord_then_the_usable_themes() {
        let report = r#"{"active":"orchid","themes":[
            {"id":"orchid","name":"Midnight Orchid","description":"Violet","usable":true},
            {"id":"broken","name":"Broken","description":"","usable":false},
            {"id":"aurora","name":"Aurora","description":"","usable":true}]}"#;
        let entries = entries(report);
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["Discord", "Midnight Orchid", "Aurora"]);
        assert!(!entries[0].active);
        assert!(entries[1].active);
        assert_eq!(entries[1].id, "orchid");
    }

    #[test]
    fn discord_is_in_use_without_a_theme() {
        let entries = entries(r#"{"active":null,"themes":[]}"#);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].active);
        assert!(entries[0].id.is_empty());
    }
}
