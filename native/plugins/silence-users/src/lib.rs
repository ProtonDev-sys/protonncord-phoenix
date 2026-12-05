//! SilenceUsers: Equicord's plugin of the same name for Phoenix. Messages
//! from the users you list never show a notification, play a sound, or
//! count toward unread and mention badges. They still show in chat.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::ids;
use serde_json::json;
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[Opt::section("Silence", ""), Opt::text("users", "Users", "User IDs, separated by commas", "")];

/// The rules for the users written in `text`.
fn rules(text: &str) -> String {
    let mut users: Vec<u64> = ids(text).into_iter().filter(|&id| id != 0).collect();
    users.sort_unstable();
    json!({"silence": users.iter().map(u64::to_string).collect::<Vec<_>>()}).to_string()
}

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    fn apply(&self) {
        let users = self.options.text("users");
        let result = self.host.events().and_then(|events| events.set_notification_rules(&rules(&users)));
        match result {
            Ok(()) => {}
            Err(status) => {
                self.options.set_notice("This Phoenix build cannot silence notifications: see ProtonnCord → Developer.");
                self.host.log(LogLevel::WARN, &format!("could not set the notification rules: status {status}"));
            }
        }
    }
}

struct SilenceUsers {
    shared: Arc<Shared>,
}

impl Plugin for SilenceUsers {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("SilenceUsers", "Messages from these users never ping you.")?;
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
    type: SilenceUsers,
    id: "protonncord.silence-users",
    name: "SilenceUsers",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage", "desktop"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listed_users_become_the_rules() {
        assert_eq!(rules("41, 40 x 40"), r#"{"silence":["40","41"]}"#);
        assert_eq!(rules(""), r#"{"silence":[]}"#);
    }
}
