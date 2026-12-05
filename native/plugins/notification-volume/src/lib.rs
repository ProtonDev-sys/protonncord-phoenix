//! NotificationVolume: Equicord's plugin of the same name for Phoenix.
//! Notification sounds, and their preview in Discord's settings, play at a
//! percentage of their volume.

use protoncord_phoenix_api::{
    Client, Host, INVALID_ARGUMENT, PcStr, Plugin, Status, TWEAK_NOTIFICATION_VOLUME, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const OPTIONS: &[Opt] = &[
    Opt::section("Volume", ""),
    Opt::text("volume", "Volume", "Of notification sounds, from 0 to 100 percent", "100"),
];

struct NotificationVolume {
    client: Client,
    options: Options,
}

impl NotificationVolume {
    fn apply(&self) -> Result<(), Status> {
        let volume = self.options.text("volume").trim().trim_end_matches('%').trim().to_owned();
        let result = self.client.set(TWEAK_NOTIFICATION_VOLUME, &volume);
        match result {
            Err(INVALID_ARGUMENT) => self.options.set_notice("Volume is a whole number from 0 to 100."),
            Err(UNSUPPORTED) => self.options.set_notice("This Phoenix build cannot change the volume of notification sounds."),
            Err(_) => self.options.set_notice("Could not change the volume of notification sounds."),
            Ok(()) => self.options.set_notice(""),
        }
        result
    }
}

impl Plugin for NotificationVolume {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("NotificationVolume", "Notification sounds play quieter.")?;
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
        let plugin = unsafe { &*user.cast::<NotificationVolume>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: NotificationVolume,
    id: "protonncord.notification-volume",
    name: "NotificationVolume",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage", "desktop"]
}
