//! CopyMessageTimestamp: a message's menu gets items that copy when it was
//! sent as Discord timestamp markdown, such as `<t:1700000000:f>`, which
//! everyone sees in their own time zone. Each style is a switch.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_COPY, MENU_MESSAGE, MenuClick, MenuItem, Menus, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_message, id_field, snowflake_millis};
use std::{ffi::c_void, sync::Arc};

/// Each style: its option, its item's label, which is its option's title
/// too, and Discord's letter for it.
const STYLES: &[(&str, &str, char)] = &[
    ("full", "Copy Timestamp", 'f'),
    ("relative", "Copy Relative Timestamp", 'R'),
    ("date", "Copy Date", 'd'),
    ("time", "Copy Time", 't'),
];

const OPTIONS: &[Opt] = &[
    Opt::switch("full", "Copy Timestamp", "4 December 2026 21:30", true),
    Opt::switch("relative", "Copy Relative Timestamp", "2 hours ago", true),
    Opt::switch("date", "Copy Date", "04/12/2026", false),
    Opt::switch("time", "Copy Time", "21:30", false),
];

/// The markdown for a message sent at `millis`, in `style`.
fn markdown(millis: u64, style: char) -> String {
    format!("<t:{}:{style}>", millis / 1000)
}

struct CopyMessageTimestamp {
    host: Host,
    options: Arc<Options>,
    menus: Menus,
}

impl CopyMessageTimestamp {
    fn show_items(&self) -> Result<(), Status> {
        let items: Vec<MenuItem<'_>> = STYLES
            .iter()
            .filter(|(id, ..)| self.options.on(id))
            .map(|&(id, label, _)| MenuItem { menu: MENU_MESSAGE, id, label, flags: 0, icon: MENU_ICON_COPY })
            .collect();
        self.menus.set_items(&items)
    }

    fn event(&self, id: &str, value: u8) {
        if self.options.handle(id, value).is_ok() {
            let _ = self.show_items();
        }
    }
}

fn clicked(host: Host, click: &MenuClick<'_>) {
    let Some(&(_, _, style)) = STYLES.iter().find(|(id, ..)| *id == click.item) else { return };
    let Some(id) = clicked_message(click.target).and_then(|message| id_field(&message, "id")) else { return };
    let text = markdown(snowflake_millis(id), style);
    match host.desktop().and_then(|desktop| desktop.set_clipboard_text(&text)) {
        Ok(()) => host.log(LogLevel::INFO, &format!("copied {text}")),
        Err(status) => host.log(LogLevel::WARN, &format!("could not copy the timestamp: {status}")),
    }
}

impl Plugin for CopyMessageTimestamp {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), menus: host.menus()? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("CopyMessageTimestamp", "Copy when a message was sent, as a timestamp everyone sees in their own time.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let host = self.host;
        self.menus.set_handler(move |click| clicked(host, click))?;
        self.show_items()
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<CopyMessageTimestamp>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.event(id, value);
        }
    });
}

export_plugin! {
    type: CopyMessageTimestamp,
    id: "protonncord.copy-message-timestamp",
    name: "CopyMessageTimestamp",
    version: "0.1.0",
    capabilities: ["menus", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_option_is_called_what_its_item_is() {
        for ((id, label, _), option) in STYLES.iter().zip(OPTIONS) {
            assert!(matches!(option, Opt::Switch { id: own, title, .. } if own == id && title == label));
        }
        assert_eq!(STYLES.len(), OPTIONS.len());
    }

    #[test]
    fn timestamps_are_whole_seconds_in_the_style_asked() {
        assert_eq!(markdown(1_462_015_105_796, 'f'), "<t:1462015105:f>");
        assert_eq!(markdown(1_462_015_105_796, 'R'), "<t:1462015105:R>");
    }
}
