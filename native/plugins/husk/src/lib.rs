//! Husk: a message's menu gets Husk, which reacts to the message with the
//! husk emoji (or the emoji set on the plugin's page) as you.

use protoncord_phoenix_api::{
    Expressions, Host, LogLevel, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_message, id_field};
use std::{ffi::c_void, sync::Arc};

/// The husk emoji on the Vencord server.
const HUSK: &str = "husk:1026532993923293184";

const OPTIONS: &[Opt] = &[
    Opt::section("Reaction", ""),
    Opt::text("emoji", "Emoji", "A standard emoji, or a server's as name:id", HUSK),
];

/// The emoji to react with: the option, or the husk when it is empty.
fn emoji(option: &str) -> &str {
    match option.trim() {
        "" => HUSK,
        text => text,
    }
}

/// The message a click was on: its channel and ID.
fn target(click: &MenuClick<'_>) -> Option<(u64, u64)> {
    let message = clicked_message(click.target)?;
    Some((id_field(&message, "channel_id")?, id_field(&message, "id")?))
}

struct Husk {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for Husk {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("Husk", "Adds Husk to each message's menu, which reacts with the husk emoji.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, options) = (self.host, Arc::clone(&self.options));
        let expressions = host.expressions()?;
        let menus = host.menus()?;
        menus.set_handler(move |click| clicked(host, expressions, &options, click))?;
        menus.set_items(&[MenuItem { menu: MENU_MESSAGE, id: "husk", label: "Husk", flags: 0, icon: 0 }])
    }
}

fn clicked(host: Host, expressions: Expressions, options: &Options, click: &MenuClick<'_>) {
    if click.item != "husk" {
        return;
    }
    let Some((channel, message)) = target(click) else { return };
    let option = options.text("emoji");
    let emoji = emoji(&option);
    match expressions.react(channel, message, emoji) {
        Ok(()) => host.log(LogLevel::INFO, &format!("reacted with {emoji}")),
        Err(status) => host.log(LogLevel::WARN, &format!("could not react: {status}")),
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<Husk>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: Husk,
    id: "protonncord.husk",
    name: "Husk",
    version: "0.1.0",
    capabilities: ["menus", "expressions", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_option_is_the_husk() {
        assert_eq!(emoji(""), HUSK);
        assert_eq!(emoji("  "), HUSK);
        assert_eq!(emoji(" 💀 "), "💀");
        assert_eq!(emoji("skull:123"), "skull:123");
    }

    #[test]
    fn a_click_names_its_message() {
        let target = r#"{"message": {"id": "22", "channel_id": "11", "author_id": "33"}}"#;
        let click = MenuClick { menu: MENU_MESSAGE, item: "husk", target };
        assert_eq!(super::target(&click), Some((11, 22)));
        let click = MenuClick { menu: MENU_MESSAGE, item: "husk", target: "{}" };
        assert_eq!(super::target(&click), None);
    }
}
