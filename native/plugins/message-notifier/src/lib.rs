//! MessageNotifier: Equicord's plugin of the same name for Phoenix. Shows a
//! notification when one of the people you pick sends a message anywhere
//! you can see it: who and where, and what it says.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Host, LogLevel, PcStr, Plugin, Status, event_bit, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::pings;
use serde_json::Value;
use std::{ffi::c_void, sync::Arc};

const OPTIONS: &[Opt] = &[Opt::people("users", "People", "Always Notify Me")];

/// The longest text of a message shown.
const LONGEST: usize = 200;

struct Shared {
    host: Host,
    options: Options,
}

impl Shared {
    /// Listens to messages while there is somebody to notify of.
    fn listen(self: &Arc<Self>) -> Result<(), Status> {
        let events = self.host.events()?;
        if self.options.ids("users").is_empty() {
            return events.unsubscribe();
        }
        let shared = Arc::clone(self);
        events.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| shared.event(event))
    }

    fn event(&self, event: &Event<'_>) {
        // Nearly every message ends here, before it is parsed.
        if !self.options.ids("users").contains(&event.user) {
            return;
        }
        let message: Value = serde_json::from_str(event.json).unwrap_or(Value::Null);
        if !pings::written(&message) {
            return;
        }
        let Ok(events) = self.host.events() else { return };
        let title = pings::title(&message, &pings::place(events, event));
        if let Err(status) = events.notify(&title, &pings::said(&message, LONGEST), "", 0) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
    }
}

struct MessageNotifier {
    shared: Arc<Shared>,
}

impl Plugin for MessageNotifier {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)? }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("MessageNotifier", "Notifies you whenever the people you pick send a message.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        shared.listen()
    }

    fn stop(&mut self) -> Result<(), Status> {
        if let Ok(events) = self.shared.host.events() {
            let _ = events.unsubscribe();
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
            && let Err(status) = shared.listen()
        {
            shared.host.log(LogLevel::WARN, &format!("could not listen to messages: status {status}"));
        }
    });
}

export_plugin! {
    type: MessageNotifier,
    id: "protonncord.message-notifier",
    name: "MessageNotifier",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage"]
}
