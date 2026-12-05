//! IgnoreCalls: Equicord's plugin of the same name for Phoenix. A call in
//! a DM or group DM you list, or from someone you list, does not ring: no
//! ringing sound, no incoming call window or notification. The others in
//! it still see it ringing, as when a call is left unanswered, and you can
//! still join it from the conversation.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::ids;
use serde_json::json;
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[
    Opt::section("Ignore", ""),
    Opt::text("ids", "Calls from", "User IDs, or DM and group DM channel IDs, separated by commas", ""),
];

/// The rules for the IDs written in `text`.
fn rules(text: &str) -> String {
    let mut ignored: Vec<u64> = ids(text).into_iter().filter(|&id| id != 0).collect();
    ignored.sort_unstable();
    ignored.dedup();
    json!({"ignore_calls": ignored.iter().map(u64::to_string).collect::<Vec<_>>()}).to_string()
}

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    fn apply(&self) {
        let ignored = self.options.text("ids");
        let result = self.host.events().and_then(|events| events.set_notification_rules(&rules(&ignored)));
        if let Err(status) = result {
            self.options.set_notice("This Phoenix build cannot ignore calls: see ProtonnCord → Developer.");
            self.host.log(LogLevel::WARN, &format!("could not set the call rules: status {status}"));
        }
    }
}

struct IgnoreCalls {
    shared: Arc<Shared>,
}

impl Plugin for IgnoreCalls {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("IgnoreCalls", "Calls from these people or conversations never ring.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        shared.apply();
        Ok(())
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
            shared.apply();
        }
    });
}

export_plugin! {
    type: IgnoreCalls,
    id: "protonncord.ignore-calls",
    name: "IgnoreCalls",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listed_ids_become_the_rules() {
        assert_eq!(rules("41, 40 x 40"), r#"{"ignore_calls":["40","41"]}"#);
        assert_eq!(rules(""), r#"{"ignore_calls":[]}"#);
    }
}
