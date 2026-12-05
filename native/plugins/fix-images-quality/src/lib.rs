//! FixImagesQuality: Vencord's plugin of the same name for Phoenix. Images
//! in chat load at full resolution instead of at the size Phoenix draws
//! them, or attachments as their original file. The host changes the
//! addresses Phoenix asks Discord's media proxy for; the plugin chooses how.

use protoncord_phoenix_api::{
    Client, Host, PcStr, Plugin, Status, TWEAK_IMAGE_QUALITY, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const OPTIONS: &[Opt] = &[
    Opt::section("Images", "Up to 2000 by 1200 pixels' worth; larger images are scaled to that"),
    Opt::switch("original", "Original files", "Attachments load as the file itself. GIFs then always play", false),
];

/// The value for the host.
fn value(original: bool) -> &'static str {
    if original { "original" } else { "full" }
}

struct FixImagesQuality {
    client: Client,
    options: Options,
}

impl FixImagesQuality {
    fn apply(&self) -> Result<(), Status> {
        let result = self.client.set(TWEAK_IMAGE_QUALITY, value(self.options.on("original")));
        self.options.set_notice(match result {
            Err(UNSUPPORTED) => "This Phoenix build cannot change how images load.",
            Err(_) => "Could not change how images load.",
            Ok(()) => "",
        });
        result
    }
}

impl Plugin for FixImagesQuality {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("FixImagesQuality", "Images in chat load at full resolution.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        match self.apply() {
            // Said on the page; the plugin stays on.
            Err(UNSUPPORTED) => Ok(()),
            result => result,
        }
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<FixImagesQuality>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: FixImagesQuality,
    id: "protonncord.fix-images-quality",
    name: "FixImagesQuality",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_switch_chooses_the_value() {
        assert_eq!(super::value(false), "full");
        assert_eq!(super::value(true), "original");
    }
}
