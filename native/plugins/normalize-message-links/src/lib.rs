//! NormalizeMessageLinks: Equicord's plugin of the same name for Phoenix.
//! Links into Discord Canary and PTB (`canary.discord.com`,
//! `ptb.discord.com`) become plain `discord.com` links, in messages shown
//! and in the messages you send, so they open in whichever client the
//! reader uses.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{edit_content, render::change_content};
use regex::Regex;
use std::{
    borrow::Cow,
    ffi::c_void,
    sync::{Arc, LazyLock},
};

const OPTIONS: &[Opt] = &[
    Opt::switch("shown", "In messages shown", "", true),
    Opt::switch("sent", "In messages you send", "", true),
];

/// A link's start into Canary or PTB: the scheme, then the host.
static RELEASE_HOST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(https?://)(?:canary|ptb)\.(discord(?:app)?\.com)\b").expect("pattern"));

/// `text` with every Canary and PTB link pointing at `discord.com`.
fn normalize(text: &str) -> Cow<'_, str> {
    RELEASE_HOST.replace_all(text, "${1}${2}")
}

struct NormalizeMessageLinks {
    host: Host,
    options: Arc<Options>,
}

impl Plugin for NormalizeMessageLinks {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("NormalizeMessageLinks", "Turns Canary and PTB links into discord.com links.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        let shown = self.host.render().and_then(|render| render.set(move |shown| {
            if !options.on("shown") || !RELEASE_HOST.is_match(shown.json) {
                return None;
            }
            change_content(shown.json, |message| Some(normalize(&message.content).into_owned()))
        }));
        let options = Arc::clone(&self.options);
        let sent = self.host.send_hooks().and_then(|hooks| hooks.set(move |outgoing| {
            if !outgoing.body.contains(".discord") || !options.on("sent") {
                return None;
            }
            edit_content(outgoing.body, |content| Some(normalize(content).into_owned()))
        }));
        // Either works without the other.
        shown.or(sent)
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<NormalizeMessageLinks>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && id == "shown"
            && let Ok(render) = plugin.host.render()
        {
            let _ = render.refresh();
        }
    });
}

export_plugin! {
    type: NormalizeMessageLinks,
    id: "protonncord.normalize-message-links",
    name: "NormalizeMessageLinks",
    version: "0.1.0",
    capabilities: ["render", "send", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canary_and_ptb_links_become_plain() {
        assert_eq!(
            normalize("see https://canary.discord.com/channels/1/2/3 and https://PTB.discord.com/channels/4"),
            "see https://discord.com/channels/1/2/3 and https://discord.com/channels/4"
        );
        assert_eq!(normalize("http://ptb.discordapp.com/x"), "http://discordapp.com/x");
    }

    #[test]
    fn other_text_is_left_alone() {
        for text in [
            "https://discord.com/channels/1",
            "canary.discord.com without a scheme",
            "https://canary.discord.community/x",
            "https://notcanary.discord.com/x",
        ] {
            assert!(matches!(normalize(text), Cow::Borrowed(_)), "{text}");
        }
    }
}
