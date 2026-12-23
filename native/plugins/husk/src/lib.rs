//! Husk: a message's menu gets an item that reacts to the message with the
//! husk emoji (or the emoji set on the plugin's page) as you.

use protoncord_phoenix_api::{
    Expressions, Host, INVALID_ARGUMENT, LogLevel, MENU_MESSAGE, MenuClick, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_message, id_field};
use std::{ffi::c_void, sync::Arc};

/// The husk emoji on the Vencord server.
const HUSK: &str = "husk:1026532993923293184";

const DESCRIPTION: &str = "Reacts to a message with one emoji from its menu.";
const NOT_ONE: &str = "Not an emoji: it is one such as 💀, or a server's as name:id.";
const OPTIONS: &[Opt] = &[
    Opt::field("emoji", "Emoji", "💀 or name:id", HUSK),
];

/// The emoji to react with: the option, or the husk when it is empty.
fn emoji(option: &str) -> &str {
    match option.trim() {
        "" => HUSK,
        text => text,
    }
}

/// What the menu says for `emoji`: the emoji, or a server's by its name.
/// `None` for what cannot be one.
fn label(emoji: &str) -> Option<String> {
    let inner = emoji.trim_start_matches('<').trim_end_matches('>');
    let shown = match inner.rsplit_once(':') {
        Some((name, id)) if !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()) => {
            format!(":{}:", name.rsplit(':').next().filter(|name| !name.is_empty())?)
        }
        None if !inner.is_ascii() => inner.to_owned(),
        _ => return None,
    };
    let label = format!("React With {shown}");
    (label.chars().count() <= 64).then_some(label)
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
        self.options.publish("Husk", DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let (host, options) = (self.host, Arc::clone(&self.options));
        let expressions = host.expressions()?;
        let menus = host.menus()?;
        menus.set_handler(move |click| clicked(host, expressions, &options, click))?;
        self.show_item()
    }
}

impl Husk {
    /// The menu's item, for the emoji set, and what is wrong with it if it
    /// is none.
    fn show_item(&self) -> Result<(), Status> {
        let option = self.options.text("emoji");
        let label = label(emoji(&option));
        self.options.set_notice(if label.is_some() { "" } else { NOT_ONE });
        let item = label.as_deref().map(|label| MenuItem { menu: MENU_MESSAGE, id: "husk", label, flags: 0, icon: 0 });
        self.host.menus()?.set_items(item.as_slice())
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
        Err(status) => {
            if status == INVALID_ARGUMENT {
                options.set_notice(NOT_ONE);
            }
            host.log(LogLevel::WARN, &format!("could not react: {status}"));
        }
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<Husk>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.show_item();
        }
    });
}

export_plugin! {
    type: Husk,
    id: "protonncord.husk",
    name: "Husk",
    version: "0.1.0",
    capabilities: ["menus", "expressions", "settings", "storage"]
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
    fn the_menu_says_which_emoji() {
        assert_eq!(label("💀").as_deref(), Some("React With 💀"));
        assert_eq!(label(HUSK).as_deref(), Some("React With :husk:"));
        assert_eq!(label("a:party:123").as_deref(), Some("React With :party:"));
        assert_eq!(label("<:husk:123>").as_deref(), Some("React With :husk:"));
        for not in ["skull", ":skull:", "skull:", ":123", "husk:12a"] {
            assert_eq!(label(not), None, "{not}");
        }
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
