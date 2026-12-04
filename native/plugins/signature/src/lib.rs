//! Signature: Equicord's plugin of the same name for Phoenix. Each message
//! you send ends with a line of your own, after an optional header such as
//! `>` that quotes it.

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL, Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::edit_content;
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Signature", ""),
    Opt::switch("on", "Add a signature", "At the end of each message you send", true),
    Opt::text("name", "Signature", "The line added", "a chronic discord user"),
    Opt::text("header", "Header", "Before the signature: > quotes it", ">"),
    Opt::switch("button", "Composer button", "A button beside the message box turns the signature on and off", true),
];

struct Signature {
    host: Host,
    options: Arc<Options>,
}

/// `content` with the signature after it.
fn signed(content: &str, header: &str, name: &str) -> String {
    if header.is_empty() { format!("{content}\n{name}") } else { format!("{content}\n{header} {name}") }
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
            if outgoing.message != 0 || !options.on("on") || name.is_empty() {
                return None;
            }
            edit_content(outgoing.body, |content| Some(signed(content, &options.text("header"), &name)))
        })?;
        self.show_button()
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
    capabilities: ["send", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_signature_follows_on_its_own_line() {
        assert_eq!(super::signed("hi", ">", "me"), "hi\n> me");
        assert_eq!(super::signed("hi", "", "me"), "hi\nme");
    }
}
