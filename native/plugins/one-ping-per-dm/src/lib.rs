//! OnePingPerDM: Vencord's plugin of the same name for Phoenix. A DM pings
//! once, for its first message, until you read it or answer; the messages
//! after that still count toward its unread badge.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, UNSUPPORTED, export_plugin,
    options::{Opt, Options},
};
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::switch("dms", "DMs", "", true),
    Opt::switch("groups", "Group DMs", "", true),
];

fn rules(dms: bool, groups: bool) -> String {
    format!(r#"{{"once":{{"dms":{dms},"groups":{groups}}}}}"#)
}

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    fn apply(&self) -> Result<(), Status> {
        let rules = rules(self.options.on("dms"), self.options.on("groups"));
        self.host.events().and_then(|events| events.set_notification_rules(&rules)).inspect_err(|status| {
            self.options.set_notice("Could not change which messages ping.");
            self.host.log(LogLevel::WARN, &format!("could not set the notification rules: status {status}"));
        })
    }
}

struct OnePingPerDm {
    shared: Arc<Shared>,
}

impl Plugin for OnePingPerDm {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("OnePingPerDM", "A DM pings once until you read it.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        match shared.apply() {
            // Nothing is left of the plugin without them: the page says it
            // needs an update.
            Err(UNSUPPORTED) => Err(UNSUPPORTED),
            _ => Ok(()),
        }
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.set_notification_rules("{}");
        }
        Ok(())
    }
}

unsafe extern "C" fn on_setting(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() }
            && shared.options.handle(id, value) == Ok(true)
        {
            let _ = shared.apply();
        }
    });
}

export_plugin! {
    type: OnePingPerDm,
    id: "protonncord.one-ping-per-dm",
    name: "OnePingPerDM",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_become_the_rules() {
        assert_eq!(rules(true, false), r#"{"once":{"dms":true,"groups":false}}"#);
    }
}
