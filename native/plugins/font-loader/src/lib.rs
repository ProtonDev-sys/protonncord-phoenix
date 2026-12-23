//! FontLoader: Vencord's plugin of the same name for Phoenix. Phoenix's
//! text, code and headings are drawn in fonts installed on the PC, through
//! a `protoncord.theme` layer over the active theme.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::serde_json::{Value, json};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::font("text", "Text", "Phoenix's own"),
    Opt::font("code", "Code", "Phoenix's own"),
    Opt::switch("headings", "Headings in the text font", "", true),
];

struct FontLoader {
    host: Host,
    options: Arc<Options>,
}

/// The layer for these choices: a family per slot, `null` to keep Phoenix's.
fn layer(text: &str, code: &str, headings: bool) -> String {
    let family = |name: &str| if name.trim().is_empty() { Value::Null } else { Value::from(name.trim()) };
    let headings = if headings { family(text) } else { Value::Null };
    json!({ "fonts": { "text": family(text), "code": family(code), "headings": headings } }).to_string()
}

impl FontLoader {
    fn apply(&self) {
        let layer = layer(&self.options.text("text"), &self.options.text("code"), self.options.on("headings"));
        let taken = self.host.theme().and_then(|theme| theme.set_layer(&layer));
        self.options.set_notice(if taken.is_ok() { "" } else { "Phoenix did not take these fonts." });
    }
}

impl Plugin for FontLoader {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("FontLoader", "Draws Phoenix's text in fonts installed on your PC.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        self.apply();
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<FontLoader>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value).unwrap_or(false)
        {
            plugin.apply();
        }
    });
}

export_plugin! {
    type: FontLoader,
    id: "protonncord.font-loader",
    name: "FontLoader",
    version: "0.1.0",
    capabilities: ["theme", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layer_names_each_chosen_font() {
        let value: Value = protonncord_plugin_kit::serde_json::from_str(&layer(" Inter ", "", true)).unwrap();
        assert_eq!(value["fonts"]["text"], "Inter");
        assert_eq!(value["fonts"]["code"], Value::Null);
        assert_eq!(value["fonts"]["headings"], "Inter");
        let value: Value = protonncord_plugin_kit::serde_json::from_str(&layer("Inter", "Consolas", false)).unwrap();
        assert_eq!(value["fonts"]["headings"], Value::Null);
        assert_eq!(value["fonts"]["code"], "Consolas");
    }
}
