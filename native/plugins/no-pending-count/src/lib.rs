//! NoPendingCount: Vencord's plugin of the same name for Phoenix. The DM
//! list shows no count beside Friends for pending friend requests, or
//! beside Message Requests, as the user picks.

use protoncord_phoenix_api::{
    Client, Host, PcStr, Plugin, Status, TWEAK_NO_PENDING_COUNT, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::ffi::c_void;

const OPTIONS: &[Opt] = &[
    Opt::section("Hide", ""),
    Opt::switch("friends", "Friend requests", "The count beside Friends", true),
    Opt::switch("requests", "Message requests", "The count beside Message Requests", true),
];

/// The tweak's value for the counts picked, or `None` for none.
fn value(friends: bool, requests: bool) -> Option<&'static str> {
    match (friends, requests) {
        (true, true) => Some("friends,requests"),
        (true, false) => Some("friends"),
        (false, true) => Some("requests"),
        (false, false) => None,
    }
}

struct NoPendingCount {
    client: Client,
    options: Options,
}

impl NoPendingCount {
    fn apply(&self) -> Result<(), Status> {
        let result = match value(self.options.on("friends"), self.options.on("requests")) {
            Some(value) => self.client.set(TWEAK_NO_PENDING_COUNT, value),
            None => self.client.clear(TWEAK_NO_PENDING_COUNT),
        };
        match result {
            Err(UNSUPPORTED) => self.options.set_notice("This Phoenix build's DM list was not found; the counts still show."),
            Err(_) => self.options.set_notice("Could not hide the counts."),
            Ok(()) => self.options.set_notice(""),
        }
        result
    }
}

impl Plugin for NoPendingCount {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { client: host.client()?, options: Options::load(host, OPTIONS)? })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("NoPendingCount", "No count of pending requests in the DM list.")?;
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
        let plugin = unsafe { &*user.cast::<NoPendingCount>() };
        if let Ok(id) = unsafe { id.as_str() }
            && plugin.options.handle(id, value) == Ok(true)
        {
            let _ = plugin.apply();
        }
    });
}

export_plugin! {
    type: NoPendingCount,
    id: "protonncord.no-pending-count",
    name: "NoPendingCount",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_the_counts_picked() {
        assert_eq!(super::value(true, true), Some("friends,requests"));
        assert_eq!(super::value(false, true), Some("requests"));
        assert_eq!(super::value(false, false), None);
    }
}
