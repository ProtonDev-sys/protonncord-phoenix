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
    options::{Opt, Options, table_text},
};
use protonncord_plugin_kit::{
    clicked_message,
    render::Change,
    saved::{Saved, take_over},
};
use std::{
    ffi::c_void,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const DESCRIPTION: &str = "Hides an encrypted message inside an ordinary-looking one.";
const ITEM: &str = "open-hidden";
/// How much of a secret is drawn under its message: Discord's lines under
/// a message are at most 300 characters, and at most 8.
const LINE: usize = 300;
const LINES: usize = 8;

/// The password until another is typed, as Vencord's.
const USUAL: &str = "password";
/// How many messages' secrets are kept: opening one takes a while, on
/// purpose, and a message is drawn many times.
const KEPT: usize = 64;

const OPTIONS: &[Opt] = &[
    Opt::text("password", "Password", "", USUAL),
    Opt::table("others", "Also open with", &["Password"]),
];

/// The password that hides and the others that open, in place of what was
/// one list of both with commas.
fn passwords_before(saved: &Saved) -> Vec<(&'static str, String)> {
    let list = saved.text("passwords").unwrap_or_default();
    let mut passwords = list.split(',').map(str::trim).filter(|password| !password.is_empty());
    let Some(first) = passwords.next() else { return Vec::new() };
    let others: Vec<[&str; 1]> = passwords.map(|password| [password]).collect();
    vec![("password", first.to_owned()), ("others", table_text(&others))]
}

/// The password that hides a message.
fn password(options: &Options) -> String {
    let typed = options.text("password");
    if typed.trim().is_empty() { USUAL.to_owned() } else { typed }
}

/// Every password that opens one, that one first. With the usual one goes
/// the other that messages were hidden with before any was typed.
fn passwords(options: &Options) -> Vec<String> {
    let hides = password(options);
    let before = (hides == USUAL).then(|| "Password".to_owned());
    let others = options.rows("others").into_iter().filter_map(|row| row.into_iter().next());
    std::iter::once(hides).chain(before).chain(others.map(|other| other.trim().to_owned())).collect()
}

/// What messages were found to hide: by a hash of the message's text and
/// the passwords tried, `None` for one none of them opens.
#[derive(Default)]
struct Opened(Mutex<Vec<(u64, Option<String>)>>);

impl Opened {
    fn list(&self) -> MutexGuard<'_, Vec<(u64, Option<String>)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What `content` hides, opened with one of `passwords`, and whether it
    /// was known already.
    fn get(&self, content: &str, passwords: &[String]) -> (Option<String>, bool) {
        let mut hasher = DefaultHasher::new();
        (content, passwords).hash(&mut hasher);
        let key = hasher.finish();
        if let Some((_, secret)) = self.list().iter().find(|(known, _)| *known == key) {
            return (secret.clone(), true);
        }
        let secret = steg::open(content, passwords.iter().map(String::as_str));
        let mut list = self.list();
        if list.len() == KEPT {
            list.remove(0);
        }
        list.push((key, secret.clone()));
        (secret, false)
    }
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

/// Puts the menu item that opens a message with another password in place.
fn show_item(host: Host) -> Result<(), Status> {
    host.menus()?.set_items(&[MenuItem {
        menu: MENU_MESSAGE,
        id: ITEM,
        label: "Open Hidden Message",
        flags: MENU_ITEM_NEEDS_TEXT,
        icon: MENU_ICON_NONE,
    }])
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
        let password = password(&self.options);
        let pick = |words: usize| salt().map_or(0, |random| usize::from(random[0]) % words.max(1));
        let text = steg::hide(&format!("{secret}{}", steg::MARK), &password, &cover, salt()?, pick)
            .ok_or(protoncord_phoenix_api::INVALID_ARGUMENT)?;
        if !fits(&text) {
            let body = "Hidden, it would be longer than a message may be. Hide less, or say it in a shorter cover.";
            desktop.show(&Dialog { title: "Too long", body, markdown: false, buttons: &[], image: None, active: None })?;
            return Ok(());
        }
        if let Err(status) = self.host.send_hooks().and_then(|hooks| hooks.insert_text(channel, &text)) {
            let body = "It could not be put in the message box.";
            desktop.show(&Dialog { title: "Not hidden", body, markdown: false, buttons: &[], image: None, active: None })?;
            return Err(status);
        }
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
        take_over(host, "password", &["passwords"], passwords_before);
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("InvisibleChat", DESCRIPTION)?;
        let settings = self.options.settings();
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { settings.set_handler(Some(on_event), (self as *mut Self).cast())? };
        let _ = settings.set_composer_icon("EyeSlash");
        let hides = settings.set_composer(0, COMPOSER_NEUTRAL, "Hide a message in your text");

        let plugin: *const Self = self;
        let plugin = plugin as usize;
        let asks = self.host.menus().and_then(|menus| {
            menus.set_handler(move |click| {
                // SAFETY: the plugin instance outlives its handlers; the host
                // drains them before dropping it.
                let plugin = unsafe { &*(plugin as *const Self) };
                if let Err(status) = plugin.open_with(click) {
                    plugin.host.log(LogLevel::WARN, &format!("could not open a hidden message: {status}"));
                }
            })
        });
        if let Err(status) = asks {
            self.host.log(LogLevel::WARN, &format!("no other password can be tried: {status}"));
        }

        let (host, options, opened) = (self.host, Arc::clone(&self.options), Opened::default());
        // Every message's menu would have the item, so it waits until there
        // is a message it opens.
        let has_item = AtomicBool::new(asks.is_err());
        let opens = self.host.render().and_then(|render| {
            render.set(move |shown_message| {
                if !shown_message.json.contains(steg::ZWC) {
                    return None;
                }
                let message = protonncord_plugin_kit::render::message(shown_message.json)?;
                if !steg::holds_secret(&message.content) {
                    return None;
                }
                let (secret, known) = opened.get(&message.content, &passwords(&options));
                let change = match secret {
                    Some(secret) => {
                        if !known {
                            host.log(LogLevel::INFO, "opened a hidden message with a saved password");
                        }
                        shown(&secret)
                    }
                    None => {
                        if !has_item.swap(true, Ordering::Relaxed)
                            && let Err(status) = show_item(host)
                        {
                            host.log(LogLevel::WARN, &format!("could not set the menu item: {status}"));
                        }
                        Change::accessory("🔒 Hides a message none of your passwords open")
                    }
                };
                change.answer()
            })
        });
        // Messages can be hidden without being able to open any, and the
        // other way round.
        hides.or(opens)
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
    fn passwords_saved_before_are_kept() {
        let before = |list: &str| passwords_before(&Saved::of(&[("passwords", list.as_bytes())]));
        assert_eq!(before("a"), [("password", "a".to_owned()), ("others", String::new())]);
        assert_eq!(before(" a ,, b,c"), [("password", "a".to_owned()), ("others", table_text(&[["b"], ["c"]]))]);
        assert!(before(" , ").is_empty());
        assert!(passwords_before(&Saved::default()).is_empty());
    }

    #[test]
    fn a_secret_is_opened_once() {
        let hidden = steg::hide(&format!("one{}", steg::MARK), "a", "two words", [1; 8], |_| 0).unwrap();
        let (right, wrong) = (["b".to_owned(), "a".to_owned()], ["b".to_owned()]);
        let opened = Opened::default();
        assert_eq!(opened.get(&hidden, &wrong), (None, false));
        assert_eq!(opened.get(&hidden, &wrong), (None, true));
        // Other passwords are tried at once.
        assert_eq!(opened.get(&hidden, &right), (Some("one".into()), false));
        assert_eq!(opened.get(&hidden, &right), (Some("one".into()), true));
        for at in 0..KEPT {
            opened.get(&at.to_string(), &wrong);
        }
        assert_eq!(opened.list().len(), KEPT);
        assert_eq!(opened.get(&hidden, &right), (Some("one".into()), false));
    }

    #[test]
    fn draws_the_secret_under_its_message() {
        assert_eq!(shown("one\ntwo").accessories, ["🔓 one", "two"]);
        assert_eq!(shown(&"x".repeat(400)).accessories[0].chars().count(), LINE);
        assert_eq!(shown(&"a\n".repeat(20)).accessories.len(), LINES);
        assert_eq!(shown("").accessories, ["🔓 (nothing)"]);
    }
}
