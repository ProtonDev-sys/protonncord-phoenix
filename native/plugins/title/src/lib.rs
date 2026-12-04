//! Title: Equicord's plugin of the same name for Phoenix. The window title
//! says a name of your own where it says "Discord", as in
//! "#general | Server - ProtonnCord".

use protoncord_phoenix_api::{
    Client, Host, PcStr, Plugin, Status, TWEAK_TITLE, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const OPTIONS: &[Opt] = &[
    Opt::section("Title", ""),
    Opt::text("name", "Name", "Shown in the window title for Discord", "ProtonnCord"),
];

struct Title {
    client: Client,
    options: Options,
}

impl Title {
    fn apply(&self) -> Result<(), Status> {
        let name = self.options.text("name");
        let result =
            if name.trim().is_empty() { self.client.clear(TWEAK_TITLE) } else { self.client.set(TWEAK_TITLE, &name) };
        match result {
            Err(UNSUPPORTED) => self.options.set_notice("This Phoenix build cannot change the window title."),
            Err(_) => self.options.set_notice("Could not change the window title."),
            Ok(()) => {}
        }
        result
    }
}

impl Plugin for Title {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("Title", "Puts a name of your own in the window title where it says Discord.")?;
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
        let plugin = unsafe { &*user.cast::<Title>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: Title,
    id: "protonncord.title",
    name: "Title",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage", "desktop"]
}
