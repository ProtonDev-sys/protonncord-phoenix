//! InvisibleChat: Vencord's plugin of the same name for Phoenix. A button
//! beside the message box hides a secret, encrypted with a password, inside
//! an ordinary-looking message, as zero-width characters (StegCloak, so
//! Vencord's InvisibleChat reads it and this reads Vencord's). Messages that
//! hide one are drawn with it opened underneath when one of your passwords
//! opens it; any other password can be tried from the message's menu.

mod steg;

use protoncord_phoenix_api::{
    COMPOSER_EVENT_ID, COMPOSER_NEUTRAL, Dialog, Host, LogLevel, MENU_ICON_NONE, MENU_ITEM_NEEDS_TEXT, MENU_MESSAGE,
    MenuClick, MenuItem, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{clicked_message, render::Change};
use std::{ffi::c_void, sync::Arc};

const DESCRIPTION: &str = "Hides an encrypted message inside an ordinary-looking one.";
const ITEM: &str = "open-hidden";
/// How much of a secret is drawn under its message: Discord's lines under
/// a message are at most 300 characters, and at most 8.
const LINE: usize = 300;
const LINES: usize = 8;

const OPTIONS: &[Opt] = &[
    Opt::section("Passwords", "Each opens hidden messages; the first hides yours"),
    Opt::text("passwords", "Passwords", "Separated by commas", "password, Password"),
];

/// The saved passwords, in order.
fn passwords(saved: &str) -> Vec<String> {
    saved.split(',').map(str::trim).filter(|password| !password.is_empty()).map(str::to_owned).collect()
}

/// The lines drawn under a message that hides `secret`.
fn shown(secret: &str) -> Change {
    let mut change = Change::default();
    for (index, line) in secret.lines().filter(|line| !line.trim().is_empty()).take(LINES).enumerate() {
        let prefix = if index == 0 { "🔓 " } else { "" };
        let line: String = format!("{prefix}{line}").chars().take(LINE).collect();
        change.accessories.push(line);
    }
    if change.accessories.is_empty() {
        change.accessories.push("🔓 (nothing)".into());
    }
    change
}

/// Whether `text` fits in one message and one typed line: Discord counts
/// 2000 UTF-16 units, and the host types at most 4000 bytes.
fn fits(text: &str) -> bool {
    text.encode_utf16().count() <= 2000 && text.len() <= 4000
}

/// Random bytes for a salt.
fn salt() -> Result<[u8; 8], Status> {
    let mut salt = [0u8; 8];
    getrandom::fill(&mut salt).map_err(|_| protoncord_phoenix_api::ERROR)?;
    Ok(salt)
}

struct InvisibleChat {
    host: Host,
    options: Arc<Options>,
}

impl InvisibleChat {
    /// Asks for the secret and the cover, and puts the cover with the
    /// secret hidden in it into the message box of `channel`.
    fn compose(&self, channel: u64) -> Result<(), Status> {
        let desktop = self.host.desktop()?;
        let Some(secret) = desktop.ask("Hidden message", "Next", None)? else { return Ok(()) };
        let cover = loop {
            let Some(cover) = desktop.ask("Message everyone sees, two words or more", "Hide", None)? else {
                return Ok(());
            };
            if cover.trim().split(' ').filter(|word| !word.is_empty()).count() >= 2 {
                break cover.trim().to_owned();
            }
        };
        let password = passwords(&self.options.text("passwords")).into_iter().next().unwrap_or_else(|| "password".into());
        let pick = |words: usize| salt().map_or(0, |random| usize::from(random[0]) % words.max(1));
        let text = steg::hide(&format!("{secret}{}", steg::MARK), &password, &cover, salt()?, pick)
            .ok_or(protoncord_phoenix_api::INVALID_ARGUMENT)?;
        if !fits(&text) {
            let body = "Hidden, it would be longer than a message may be. Hide less, or say it in a shorter cover.";
            desktop.show(&Dialog { title: "Too long", body, markdown: false, buttons: &[], image: None, active: None })?;
            return Ok(());
        }
        self.host.send_hooks()?.insert_text(channel, &text)?;
        self.host.log(LogLevel::INFO, &format!("hid {} characters in the message box", secret.chars().count()));
        Ok(())
    }

    /// Asks for a password and opens the clicked message's secret with it.
    fn open_with(&self, click: &MenuClick<'_>) -> Result<(), Status> {
        if click.item != ITEM {
            return Ok(());
        }
        let Some(message) = clicked_message(click.target) else { return Ok(()) };
        let content = message.get("content").and_then(|content| content.as_str()).unwrap_or_default();
        let desktop = self.host.desktop()?;
        let body = if !steg::holds_secret(content) {
            "This message hides nothing.".to_owned()
        } else {
            let Some(password) = desktop.ask("Password", "Open", None)? else { return Ok(()) };
            match steg::open(content, [password.as_str()]) {
                Some(secret) => {
                    self.host.log(LogLevel::INFO, "opened a hidden message with a password asked for");
                    secret
                }
                None => "That password does not open it.".to_owned(),
            }
        };
        desktop.show(&Dialog { title: "Hidden message", body: &body, markdown: false, buttons: &[], image: None, active: None })?;
        Ok(())
    }
}

impl Plugin for InvisibleChat {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("InvisibleChat", DESCRIPTION)?;
        let settings = self.options.settings();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { settings.set_handler(Some(on_event), (self as *mut Self).cast())? };
        let _ = settings.set_composer_icon("EyeSlash");
        settings.set_composer(0, COMPOSER_NEUTRAL, "Hide a message in your text")?;

        let (host, options) = (self.host, Arc::clone(&self.options));
        self.host.render()?.set(move |shown_message| {
            let message = protonncord_plugin_kit::render::message(shown_message.json)?;
            if !steg::holds_secret(&message.content) {
                return None;
            }
            let saved = passwords(&options.text("passwords"));
            let change = match steg::open(&message.content, saved.iter().map(String::as_str)) {
                Some(secret) => {
                    host.log(LogLevel::INFO, "opened a hidden message with a saved password");
                    shown(&secret)
                }
                None => Change::accessory("🔒 Hides a message none of your passwords open"),
            };
            change.answer()
        })?;

        let menus = self.host.menus()?;
        let plugin: *const Self = self;
        let plugin = plugin as usize;
        menus.set_handler(move |click| {
            // SAFETY: the plugin instance outlives its handlers; the host
            // drains them before dropping it.
            let plugin = unsafe { &*(plugin as *const Self) };
            if let Err(status) = plugin.open_with(click) {
                plugin.host.log(LogLevel::WARN, &format!("could not open a hidden message: {status}"));
            }
        })?;
        menus.set_items(&[MenuItem {
            menu: MENU_MESSAGE,
            id: ITEM,
            label: "Open Hidden Message",
            flags: MENU_ITEM_NEEDS_TEXT,
            icon: MENU_ICON_NONE,
        }])
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<InvisibleChat>() };
        let Ok(id) = (unsafe { id.as_str() }) else { return };
        if id == COMPOSER_EVENT_ID {
            if let Err(status) = plugin.compose(channel) {
                plugin.host.log(LogLevel::WARN, &format!("could not hide a message: {status}"));
            }
        } else if plugin.options.handle(id, value) == Ok(true)
            && let Ok(render) = plugin.host.render()
        {
            let _ = render.refresh();
        }
    });
}

export_plugin! {
    type: InvisibleChat,
    id: "protonncord.invisible-chat",
    name: "InvisibleChat",
    version: "0.1.0",
    capabilities: ["send", "render", "menus", "desktop", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_saved_passwords() {
        assert_eq!(passwords("password, Password"), ["password", "Password"]);
        assert_eq!(passwords(" a ,, b,"), ["a", "b"]);
        assert!(passwords("").is_empty());
    }

    #[test]
    fn draws_the_secret_under_its_message() {
        assert_eq!(shown("one\ntwo").accessories, ["🔓 one", "two"]);
        assert_eq!(shown(&"x".repeat(400)).accessories[0].chars().count(), LINE);
        assert_eq!(shown(&"a\n".repeat(20)).accessories.len(), LINES);
        assert_eq!(shown("").accessories, ["🔓 (nothing)"]);
    }
}
