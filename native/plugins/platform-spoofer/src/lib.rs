//! PlatformSpoofer: Equicord's plugin of the same name for Phoenix. Others
//! see you on the platform you choose: mobile, the web or a console.

use protoncord_phoenix_api::{
    Client, Host, INVALID_ARGUMENT, PcStr, Plugin, Status, TWEAK_PLATFORM, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const OPTIONS: &[Opt] = &[
    Opt::section("Platform", "Shows from Discord's next connection"),
    Opt::choice("platform", "Show me on", "", &["Android", "iOS", "Web", "Xbox", "PlayStation", "VR"], "Android"),
];

struct PlatformSpoofer {
    client: Client,
    options: Options,
}

impl PlatformSpoofer {
    fn apply(&self) -> Result<(), Status> {
        let platform = self.options.text("platform").trim().to_ascii_lowercase();
        let result = self.client.set(TWEAK_PLATFORM, &platform);
        match result {
            Err(INVALID_ARGUMENT) => self.options.set_notice("This Phoenix build does not know that platform."),
            Err(UNSUPPORTED) => self.options.set_notice("This Phoenix build cannot change its platform."),
            Err(_) => self.options.set_notice("Could not change the platform."),
            Ok(()) => self.options.set_notice(""),
        }
        result
    }
}

impl Plugin for PlatformSpoofer {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("PlatformSpoofer", "Others see you on the platform you choose.")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        match self.apply() {
            // Said on the page; the plugin stays on.
            Err(UNSUPPORTED | INVALID_ARGUMENT) => Ok(()),
            result => result,
        }
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<PlatformSpoofer>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: PlatformSpoofer,
    id: "protonncord.platform-spoofer",
    name: "PlatformSpoofer",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage"]
}
