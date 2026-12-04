//! Test only, for `cargo xtask live-menu`: a composer button whose menu is
//! longer than a small window, so the harness can see the dialog scroll.
//! It reads nothing and sends nothing.

use protoncord_phoenix_api::{
    COMPOSER_EVENT_ID, COMPOSER_NEUTRAL, Host, PcStr, Plugin, SettingsItem, Status, export_plugin,
};
use std::ffi::c_void;

/// How many groups the menu has, and how many rows each.
const GROUPS: usize = 6;
const ROWS: usize = 3;

struct Check {
    /// Boxed, so the handler's pointer to it stays good while the plugin
    /// is loaded.
    host: Box<Host>,
}

/// The menu: groups of rows the harness can tell apart, and a last row
/// with a button.
fn publish(host: Host, channel: u64) {
    let names: Vec<(String, Vec<String>)> = (1..=GROUPS)
        .map(|group| {
            let rows = (1..=ROWS).map(|row| format!("Entry {group}{row}")).collect();
            (format!("Group {group}"), rows)
        })
        .collect();
    let mut items = Vec::new();
    for (group, rows) in &names {
        items.push(SettingsItem::Section { title: group, subtitle: "" });
        items.extend(rows.iter().map(|row| SettingsItem::Text { title: row, subtitle: "" }));
    }
    items.push(SettingsItem::Section { title: "Finish", subtitle: "" });
    items.push(SettingsItem::Button { id: "last", title: "Last entry", subtitle: "", label: "Done" });
    if let Ok(settings) = host.settings() {
        let _ = settings.set_composer_menu(channel, "Menu check", "A long menu", &items);
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, channel: u64, _value: u8) {
    // SAFETY: `user` is the plugin's boxed host, which outlives its events;
    // the ID is valid for this call.
    let (host, id) = unsafe { (*user.cast::<Host>(), id.as_str()) };
    if id == Ok(COMPOSER_EVENT_ID) && channel != 0 {
        let _ = std::panic::catch_unwind(|| publish(host, channel));
    }
}

impl Plugin for Check {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host: Box::new(host) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let settings = self.host.settings()?;
        // SAFETY: the handler's user pointer is the boxed host, freed only
        // after the plugin has stopped and its events have drained.
        unsafe { settings.set_handler(Some(on_event), (&raw const *self.host).cast_mut().cast()) }?;
        settings.set_composer(0, COMPOSER_NEUTRAL, "Menu check")
    }
}

export_plugin! {
    type: Check,
    id: "protoncord.menu-check",
    name: "Menu check",
    version: "0.1.0",
    capabilities: ["settings"]
}
