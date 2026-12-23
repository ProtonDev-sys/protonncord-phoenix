//! TalkInReverse: Equicord's plugin of the same name for Phoenix. The text
//! of each message you send is sent backwards, character by character. Links,
//! mentions and server emojis stay as they are, so they keep working. A
//! button beside the message box turns it on and off.

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL, Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{edit_content, text::reversed};
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "TalkInReverse";
const DESCRIPTION: &str = "Sends your messages backwards.";

const OPTIONS: &[Opt] = &[
    Opt::switch("button", "Button beside the message box", "", true),
    // The button turns it on and off where there is one.
    Opt::only("button", "off"),
    Opt::switch("on", "Send messages backwards", "", true),
];

struct TalkInReverse {
    host: Host,
    options: Arc<Options>,
}

impl TalkInReverse {
    fn show_button(&self) -> Result<(), Status> {
        let settings = self.options.settings();
        if !self.options.on("button") {
            return settings.set_composer(0, COMPOSER_HIDDEN, "");
        }
        let _ = settings.set_composer_icon("ArrowsLeftRight");
        let on = self.options.on("on");
        settings.set_composer(
            0,
            if on { COMPOSER_ACTIVE } else { COMPOSER_NEUTRAL },
            if on { "TalkInReverse is on" } else { "TalkInReverse is off" },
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

impl Plugin for TalkInReverse {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        self.host.send_hooks()?.set(move |outgoing| {
            // An edited message is backwards already.
            if outgoing.message != 0 || !options.on("on") {
                return None;
            }
            edit_content(outgoing.body, |content| Some(reversed(content)))
        })?;
        // Messages go backwards without the button too.
        let _ = self.show_button();
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<TalkInReverse>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.event(id, value);
        }
    });
}

export_plugin! {
    type: TalkInReverse,
    id: "protonncord.talk-in-reverse",
    name: "TalkInReverse",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_go_backwards() {
        let body = r#"{"content":"abc","nonce":"1"}"#;
        let changed = edit_content(body, |content| Some(reversed(content))).unwrap();
        assert!(changed.contains(r#""content":"cba""#), "{changed}");
        // A palindrome is sent as it is.
        assert_eq!(edit_content(r#"{"content":"abba"}"#, |content| Some(reversed(content))), None);
    }
}
