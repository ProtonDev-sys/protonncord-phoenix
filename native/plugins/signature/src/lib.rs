//! Signature: Equicord's plugin of the same name for Phoenix. Each message
//! you send ends with a line of your own: quoted, small or plain.

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL, Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    edit_content,
    saved::{Saved, take_over},
    text::still_fits,
};
use std::{ffi::c_void, sync::Arc};

const QUOTED: &str = "Quoted";
const SMALL: &str = "Small";
const PLAIN: &str = "Plain";

const OPTIONS: &[Opt] = &[
    Opt::text("name", "Signature", "", USUAL_NAME),
    Opt::choice("style", "Style", "", &[QUOTED, SMALL, PLAIN], QUOTED),
    Opt::switch("button", "Button beside the message box", "", true),
    // The button turns it on and off where there is one.
    Opt::only("button", "off"),
    Opt::switch("on", "Add a signature", "", true),
];

const USUAL_NAME: &str = "a chronic discord user";

/// The style in place of what was a text before the signature: Discord's
/// marks for a quote and small text are styles now, and any other text is
/// part of the signature.
fn styled_before(saved: &Saved) -> Vec<(&'static str, String)> {
    let style = match saved.text("header").map(str::trim) {
        None | Some(">") => return Vec::new(),
        Some("-#") => SMALL,
        Some("") => PLAIN,
        Some(header) => {
            let name = saved.text("name").unwrap_or(USUAL_NAME);
            return vec![("style", PLAIN.to_owned()), ("name", format!("{header} {name}"))];
        }
    };
    vec![("style", style.to_owned())]
}

struct Signature {
    host: Host,
    options: Arc<Options>,
}

/// `content` with the signature after it.
fn signed(content: &str, style: &str, name: &str) -> String {
    let mark = match style {
        PLAIN => "",
        SMALL => "-# ",
        _ => "> ",
    };
    format!("{content}\n{mark}{name}")
}

impl Signature {
    fn show_button(&self) -> Result<(), Status> {
        let settings = self.options.settings();
        if !self.options.on("button") {
            return settings.set_composer(0, COMPOSER_HIDDEN, "");
        }
        let _ = settings.set_composer_icon("Pencil");
        let on = self.options.on("on");
        settings.set_composer(
            0,
            if on { COMPOSER_ACTIVE } else { COMPOSER_NEUTRAL },
            if on { "Signature is on" } else { "Signature is off" },
        )
    }

    fn event(&self, id: &str, value: u8) {
        let changed = if id == COMPOSER_EVENT_ID {
            self.options.set_switch("on", !self.options.on("on"))
        } else {
            self.options.handle(id, value)
        };
        if changed.is_ok() {
            let _ = self.show_button();
        }
    }
}

impl Plugin for Signature {
    fn new(host: Host) -> Result<Self, Status> {
        take_over(host, "style", &["header", "name"], styled_before);
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("Signature", "Ends each message you send with your signature.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.send_hooks()?.set(move |outgoing| {
            let name = options.text("name");
            // Edits keep the signature the message was sent with.
            if outgoing.message != 0 || !options.on("on") || name.trim().is_empty() {
                return None;
            }
            // A message with no room for it goes without: Discord would
            // refuse it.
            edit_content(outgoing.body, |content| {
                Some(signed(content, &options.text("style"), &name)).filter(|signed| still_fits(content, signed))
            })
        })?;
        // Messages are signed without the button too.
        let _ = self.show_button();
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<Signature>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.event(id, value);
        }
    });
}

export_plugin! {
    type: Signature,
    id: "protonncord.signature",
    name: "Signature",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_follows_on_its_own_line() {
        assert_eq!(signed("hi", QUOTED, "me"), "hi\n> me");
        assert_eq!(signed("hi", SMALL, "me"), "hi\n-# me");
        assert_eq!(signed("hi", PLAIN, "me"), "hi\nme");
    }

    #[test]
    fn a_header_set_before_is_a_style() {
        let styled = |values: &[(&str, &[u8])]| styled_before(&Saved::of(values));
        assert_eq!(styled(&[("name", b"me")]), []);
        assert_eq!(styled(&[("header", b">")]), []);
        assert_eq!(styled(&[("header", b"-# ")]), [("style", SMALL.to_owned())]);
        assert_eq!(styled(&[("header", b""), ("name", b"me")]), [("style", PLAIN.to_owned())]);
        assert_eq!(styled(&[("header", b"~"), ("name", b"me")]), [("style", PLAIN.to_owned()), ("name", "~ me".to_owned())]);
    }
}
