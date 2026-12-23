//! MoreQuickReactions: Vencord's plugin of the same name for Phoenix. A
//! message's hover bar offers more of your frequently used reactions than
//! Phoenix's three.

use protoncord_phoenix_api::{
    Client, Host, PcStr, Plugin, Status, TWEAK_MORE_QUICK_REACTIONS, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const DESCRIPTION: &str = "More quick reactions on a message's hover bar.";

const OPTIONS: &[Opt] = &[Opt::slider("count", "Quick reactions", (1.0, 20.0, 1.0), "", "5")];

struct MoreQuickReactions {
    client: Client,
    options: Options,
}

impl MoreQuickReactions {
    fn apply(&self) -> Result<(), Status> {
        self.client.set(TWEAK_MORE_QUICK_REACTIONS, &self.options.text("count"))
    }
}

impl Plugin for MoreQuickReactions {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("MoreQuickReactions", DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        self.apply()
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<MoreQuickReactions>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
            && plugin.apply().is_err()
        {
            plugin.options.set_notice("Could not change the number of quick reactions.");
        }
    });
}

export_plugin! {
    type: MoreQuickReactions,
    id: "protonncord.more-quick-reactions",
    name: "MoreQuickReactions",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage"]
}
