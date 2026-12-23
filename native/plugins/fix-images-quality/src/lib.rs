//! FixImagesQuality: Vencord's plugin of the same name for Phoenix. Images
//! in chat load at full resolution instead of at the size Phoenix draws
//! them, or attachments as their original file. The host changes the
//! addresses Phoenix asks Discord's media proxy for; the plugin chooses how.

use protoncord_phoenix_api::{
    Client, Host, PcStr, Plugin, Status, TWEAK_IMAGE_QUALITY, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const OPTIONS: &[Opt] = &[
    Opt::switch("original", "Original files", "GIFs then always play", false),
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
        self.client.set(TWEAK_IMAGE_QUALITY, value(self.options.on("original")))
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
        self.apply()
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<FixImagesQuality>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && plugin.apply().is_err()
        {
            plugin.options.set_notice("Could not change how images load.");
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
