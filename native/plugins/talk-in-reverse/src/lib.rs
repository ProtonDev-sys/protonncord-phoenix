//! TalkInReverse: Equicord's plugin of the same name for Phoenix. The text
//! of each message you send is sent backwards, character by character.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::edit_content;
use std::{ffi::c_void, sync::Arc};

const TITLE: &str = "TalkInReverse";
const DESCRIPTION: &str = "Sends your messages backwards.";

const OPTIONS: &[Opt] = &[
    Opt::section("Reversing", ""),
    Opt::switch("edits", "Edited messages", "Reverse a message when you edit it too", false),
];

/// `text` backwards. Characters stay whole, so accents and emoji made of
/// one character survive.
fn reversed(text: &str) -> String {
    text.chars().rev().collect()
}

struct TalkInReverse {
    host: Host,
    options: Arc<Options>,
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
            if outgoing.message != 0 && !options.on("edits") {
                return None;
            }
            edit_content(outgoing.body, |content| Some(reversed(content)))
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<TalkInReverse>() };
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = plugin.options.handle(id, value);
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
        assert_eq!(reversed("hello there"), "ereht olleh");
        assert_eq!(reversed("café ✨"), "✨ éfac");
        let body = r#"{"content":"abc","nonce":"1"}"#;
        let changed = edit_content(body, |content| Some(reversed(content))).unwrap();
        assert!(changed.contains(r#""content":"cba""#), "{changed}");
        // A palindrome is sent as it is.
        assert_eq!(edit_content(r#"{"content":"abba"}"#, |content| Some(reversed(content))), None);
    }
}
