//! CustomIdle: Equicord's plugin of the same name for Phoenix. Discord
//! shows you as idle after the minutes you choose without input, rather
//! than its own ten, or never.

use protoncord_phoenix_api::{
    Client, Host, INVALID_ARGUMENT, PcStr, Plugin, Status, TWEAK_CUSTOM_IDLE, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const OPTIONS: &[Opt] = &[
    Opt::section("Idle", ""),
    Opt::switch("never", "Never go idle", "Discord never shows you as idle on its own", false),
    Opt::text("minutes", "Minutes", "Without input before you show as idle, from 10 to 1440", "10"),
];

struct CustomIdle {
    client: Client,
    options: Options,
}

impl CustomIdle {
    fn apply(&self) -> Result<(), Status> {
        let minutes = if self.options.on("never") { "0".to_owned() } else { self.options.text("minutes").trim().to_owned() };
        let result = self.client.set(TWEAK_CUSTOM_IDLE, &minutes);
        match result {
            Err(INVALID_ARGUMENT) => self.options.set_notice("Minutes are a whole number from 10 to 1440."),
            Err(UNSUPPORTED) => self.options.set_notice("This Phoenix build cannot change when you go idle."),
            Err(_) => self.options.set_notice("Could not change when you go idle."),
            Ok(()) => self.options.set_notice(""),
        }
        result
    }
}

impl Plugin for CustomIdle {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("CustomIdle", "Choose when Discord shows you as idle, or never.")?;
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
        let plugin = unsafe { &*user.cast::<CustomIdle>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: CustomIdle,
    id: "protonncord.custom-idle",
    name: "CustomIdle",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage", "desktop"]
}
