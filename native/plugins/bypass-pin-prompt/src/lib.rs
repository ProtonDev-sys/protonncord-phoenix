//! BypassPinPrompt: Equicord's plugin of the same name for Phoenix. A
//! message's menu gets **Pin or Unpin**, which pins the message, or unpins
//! it if it is pinned, without the question Phoenix's own item asks first.
//!
//! The original changes Discord's own pin items. Phoenix's opens its
//! question from a handler that copies the message into the dialog, so
//! this adds an item of its own that makes the request through
//! `protoncord.actions` instead.

use protoncord_phoenix_api::{
    Host, LogLevel, MENU_ICON_NONE, MENU_MESSAGE, MenuClick, MenuItem, PIN_TOGGLE, PcStr, Plugin, Status, export_plugin,
    options::{Options, Row},
};
use protonncord_plugin_kit::{clicked_message, id_field};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "BypassPinPrompt";
const DESCRIPTION: &str = "Pins and unpins messages without asking first.";
const ITEM: &str = "pin";

/// The conversation and message a click is about.
fn pinned_message(click: &MenuClick<'_>) -> Option<(u64, u64)> {
    if click.item != ITEM {
        return None;
    }
    let message = clicked_message(click.target)?;
    Some((id_field(&message, "channel_id")?, id_field(&message, "id")?))
}

struct BypassPinPrompt {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for BypassPinPrompt {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, &[])?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        self.options.set_extra(vec![
            Row::Section { title: "Message menu".into(), subtitle: String::new() },
            Row::Text { title: "Pin or Unpin".into(), subtitle: "Pins the message, or unpins it, at once".into() },
        ])?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, actions, menus) = (self.host, self.host.actions()?, self.host.menus()?);
        menus.set_handler(move |click| {
            let Some((channel, message)) = pinned_message(click) else { return };
            match actions.pin(channel, message, PIN_TOGGLE) {
                Ok(true) => host.log(LogLevel::INFO, "pinned a message"),
                Ok(false) => host.log(LogLevel::INFO, "unpinned a message"),
                Err(status) => host.log(LogLevel::WARN, &format!("could not pin or unpin a message: status {status}")),
            }
        })?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: ITEM, label: "Pin or Unpin", flags: 0, icon: MENU_ICON_NONE }])
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<BypassPinPrompt>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: BypassPinPrompt,
    id: "protonncord.bypass-pin-prompt",
    name: "BypassPinPrompt",
    version: "0.1.0",
    capabilities: ["menus", "actions", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_names_the_message() {
        let target = r#"{"message":{"id":"7","channel_id":"5"}}"#;
        assert_eq!(pinned_message(&MenuClick { menu: MENU_MESSAGE, item: ITEM, target }), Some((5, 7)));
        assert_eq!(pinned_message(&MenuClick { menu: MENU_MESSAGE, item: "other", target }), None);
        assert_eq!(pinned_message(&MenuClick { menu: MENU_MESSAGE, item: ITEM, target: "{}" }), None);
    }
}
