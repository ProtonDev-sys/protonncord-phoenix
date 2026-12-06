//! MoreQuickReactions: Vencord's plugin of the same name for Phoenix. A
//! message's hover bar offers more of your frequently used reactions than
//! Phoenix's three.

use protoncord_phoenix_api::{
    Client, Host, INVALID_ARGUMENT, PcStr, Plugin, Status, TWEAK_MORE_QUICK_REACTIONS, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const DESCRIPTION: &str = "More quick reactions on a message's hover bar.";

const OPTIONS: &[Opt] = &[
    Opt::section("Reactions", ""),
    Opt::text("count", "Quick reactions", "How many the hover bar offers, from 1 to 20", "5"),
];

struct MoreQuickReactions {
    client: Client,
    options: Options,
}

impl MoreQuickReactions {
    fn apply(&self) -> Result<(), Status> {
        let count = self.options.text("count").trim().to_owned();
        let result = self.client.set(TWEAK_MORE_QUICK_REACTIONS, &count);
        match result {
            Err(INVALID_ARGUMENT) => self.options.set_notice("Quick reactions is a whole number from 1 to 20."),
            Err(UNSUPPORTED) => self.options.set_notice("This Phoenix build cannot change the number of quick reactions."),
            Err(_) => self.options.set_notice("Could not change the number of quick reactions."),
            Ok(()) => self.options.set_notice(""),
        }
        result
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
        let plugin = unsafe { &*user.cast::<MoreQuickReactions>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: MoreQuickReactions,
    id: "protonncord.more-quick-reactions",
    name: "MoreQuickReactions",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage", "desktop"]
}
