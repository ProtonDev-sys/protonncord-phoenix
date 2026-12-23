//! NotificationVolume: Equicord's plugin of the same name for Phoenix.
//! Notification sounds, and their preview in Discord's settings, play at a
//! percentage of their volume.

use protoncord_phoenix_api::{
    Client, Host, PcStr, Plugin, Status, TWEAK_NOTIFICATION_VOLUME, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

// Half, not all of it: switching the plugin on is then heard.
const OPTIONS: &[Opt] = &[Opt::slider("volume", "Volume", (0.0, 100.0, 1.0), "%", "50")];

struct NotificationVolume {
    client: Client,
    options: Options,
}

impl NotificationVolume {
    fn apply(&self) -> Result<(), Status> {
        self.client
            .set(TWEAK_NOTIFICATION_VOLUME, &self.options.text("volume"))
            .inspect_err(|_| self.options.set_notice("Could not change the volume of notification sounds."))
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
        // A build whose sounds the host cannot reach leaves the plugin
        // nothing to do: the page then says it needs an update.
        self.apply()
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
    capabilities: ["client", "settings", "storage"]
}
