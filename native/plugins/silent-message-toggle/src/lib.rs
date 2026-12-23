//! SilentMessageToggle: Vencord's plugin of the same name for Phoenix. A
//! button beside the message box marks the messages sent from there as
//! silent: Discord's suppress-notifications flag, which `@silent` sets.

use protoncord_phoenix_api::{
    COMPOSER_ACTIVE, COMPOSER_EVENT_ID, COMPOSER_HIDDEN, COMPOSER_NEUTRAL, Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{SUPPRESS_NOTIFICATIONS, edit_body, serde_json::Value};
use std::{
    collections::BTreeSet,
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const HERE: &str = "This chat";
const EVERYWHERE: &str = "Every chat";
const DESCRIPTION: &str = "A button beside the message box sends messages without notifying anyone.";

const OPTIONS: &[Opt] = &[
    // In the order of the switch this was.
    Opt::choice("everywhere", "The button is for", "", &[HERE, EVERYWHERE], HERE),
    Opt::switch("once", "Turn off after one message", "", true),
    Opt::only("once", "off"),
    Opt::switch("remember", "Keep it after a restart", "", false),
];
const NAMESPACE: &str = "state";

/// Where messages are sent silently.
#[derive(Default)]
struct Silent {
    /// With the button for every chat.
    everywhere: bool,
    channels: BTreeSet<u64>,
}

struct Shared {
    host: Host,
    options: Options,
    silent: Mutex<Silent>,
}

struct SilentMessageToggle {
    shared: Arc<Shared>,
}

/// A body with the suppress-notifications flag set, if it was not.
fn silenced(body: &str) -> Option<String> {
    edit_body(body, |fields| {
        let flags = fields.get("flags").and_then(Value::as_u64).unwrap_or(0);
        if flags & SUPPRESS_NOTIFICATIONS != 0 {
            return false;
        }
        fields.insert("flags".to_owned(), Value::from(flags | SUPPRESS_NOTIFICATIONS));
        true
    })
}

impl Shared {
    fn is_everywhere(&self) -> bool {
        self.options.text("everywhere") == EVERYWHERE
    }

    /// Whether what is on outlives a restart. It does not when it is only
    /// ever for the next message.
    fn remembers(&self) -> bool {
        self.options.on("remember") && !self.options.on("once")
    }

    fn is_silent(&self, channel: u64) -> bool {
        let everywhere = self.is_everywhere();
        let silent = self.silent.lock().unwrap_or_else(PoisonError::into_inner);
        if everywhere { silent.everywhere } else { silent.channels.contains(&channel) }
    }

    fn set_silent(&self, channel: u64, on: bool) {
        let everywhere = self.is_everywhere();
        let mut silent = self.silent.lock().unwrap_or_else(PoisonError::into_inner);
        if everywhere {
            silent.everywhere = on;
        } else if on {
            silent.channels.insert(channel);
        } else {
            silent.channels.remove(&channel);
        }
    }

    /// Keeps the state across restarts when asked to, else forgets it.
    fn save(&self) {
        let remember = self.remembers();
        let silent = self.silent.lock().unwrap_or_else(PoisonError::into_inner);
        let mut bytes = vec![u8::from(remember && silent.everywhere)];
        if remember {
            bytes.extend(silent.channels.iter().flat_map(|channel| channel.to_le_bytes()));
        }
        drop(silent);
        if let Ok(mut write) = self.host.storage().and_then(|storage| storage.begin_write(NAMESPACE)) {
            let _ = write.put(b"silent", &bytes).and_then(|()| write.commit());
        }
    }

    fn load(&self) {
        let Ok(Some(bytes)) = self.host.storage().and_then(|storage| storage.begin_read(NAMESPACE)?.get(b"silent")) else {
            return;
        };
        let Some((&everywhere, channels)) = bytes.split_first() else { return };
        let mut silent = self.silent.lock().unwrap_or_else(PoisonError::into_inner);
        silent.everywhere = everywhere == 1;
        silent.channels = channels.as_chunks::<8>().0.iter().copied().map(u64::from_le_bytes).collect();
    }

    /// The button: in `channel` when it has a state of its own, and the
    /// default everywhere else.
    fn show(&self, channel: u64) {
        let settings = self.options.settings();
        let everywhere = self.is_everywhere();
        let silent = match (self.options.on("once"), everywhere) {
            (true, _) => "Your next message notifies no one",
            (false, true) => "Your messages notify no one",
            (false, false) => "Your messages here notify no one",
        };
        let look = |on: bool| if on { (COMPOSER_ACTIVE, silent) } else { (COMPOSER_NEUTRAL, "Send silently") };
        if everywhere {
            let (state, tooltip) = look(self.is_silent(0));
            let _ = settings.set_composer(0, state, tooltip);
            if channel != 0 {
                let _ = settings.set_composer(channel, COMPOSER_HIDDEN, "");
            }
            return;
        }
        let (state, tooltip) = look(false);
        let _ = settings.set_composer(0, state, tooltip);
        if channel != 0 {
            if self.is_silent(channel) {
                let (state, tooltip) = look(true);
                let _ = settings.set_composer(channel, state, tooltip);
            } else {
                let _ = settings.set_composer(channel, COMPOSER_HIDDEN, "");
            }
        }
    }

    fn event(self: &Arc<Self>, id: &str, channel: u64, value: u8) {
        if id == COMPOSER_EVENT_ID {
            self.set_silent(channel, !self.is_silent(channel));
            if self.remembers() {
                self.save();
            }
            self.show(channel);
            return;
        }
        if self.options.handle(id, value).unwrap_or(false) {
            if id == "everywhere" {
                // Each way of keeping it starts off, and the conversations'
                // own buttons go.
                let old = std::mem::take(&mut *self.silent.lock().unwrap_or_else(PoisonError::into_inner));
                for channel in old.channels {
                    let _ = self.options.settings().set_composer(channel, COMPOSER_HIDDEN, "");
                }
            }
            // The buttons say what they do now.
            let channels = self.silent.lock().unwrap_or_else(PoisonError::into_inner).channels.clone();
            self.show(0);
            for channel in channels {
                self.show(channel);
            }
            self.save();
        }
    }
}

impl Plugin for SilentMessageToggle {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, silent: Mutex::default() };
        if shared.remembers() {
            shared.load();
        }
        Ok(Self { shared: Arc::new(shared) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let user: *mut c_void = (self as *mut Self).cast();
        let shared = &self.shared;
        shared.options.publish("SilentMessageToggle", DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let _ = shared.options.settings().set_composer_icon("BellSlash");
        shared.show(0);
        for &channel in &shared.silent.lock().unwrap_or_else(PoisonError::into_inner).channels.clone() {
            shared.show(channel);
        }
        let hooked = Arc::clone(shared);
        shared.host.send_hooks()?.set(move |outgoing| {
            if outgoing.message != 0 || !hooked.is_silent(outgoing.channel) {
                return None;
            }
            let body = silenced(outgoing.body);
            if hooked.options.on("once") {
                hooked.set_silent(outgoing.channel, false);
                // The button changes after the hook has answered.
                let later = Arc::clone(&hooked);
                let channel = outgoing.channel;
                if let Ok(task) = hooked.host.tasks().and_then(|tasks| tasks.spawn(move || later.show(channel))) {
                    task.detach();
                }
            }
            body
        })?;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<SilentMessageToggle>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.shared.event(id, channel, value);
        }
    });
}

export_plugin! {
    type: SilentMessageToggle,
    id: "protonncord.silent-message-toggle",
    name: "SilentMessageToggle",
    version: "0.1.0",
    capabilities: ["send", "settings", "storage", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_is_added_to_the_others() {
        let body = silenced(r#"{"content":"hi","flags":2}"#).unwrap();
        let value: Value = protonncord_plugin_kit::serde_json::from_str(&body).unwrap();
        assert_eq!(value["flags"], 2 | SUPPRESS_NOTIFICATIONS);
        assert_eq!(silenced(r#"{"content":"hi"}"#).map(|body| body.contains("4096")), Some(true));
        assert_eq!(silenced(&body), None);
    }
}
