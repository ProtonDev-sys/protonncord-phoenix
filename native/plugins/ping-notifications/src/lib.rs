//! PingNotifications: Equicord's plugin of the same name for Phoenix.
//! Shows a notification for mentions of you, for direct messages and, if
//! you want, for anything your friends send in servers, with mentions
//! written out as names. People you blocked and messages sent silently
//! never notify.

use protoncord_phoenix_api::{
    EVENT_MESSAGE_CREATE, Event, Host, LogLevel, PcStr, Plugin, Status, event_bit, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::pings::{self, Rules};
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const OPTIONS: &[Opt] = &[
    Opt::switch("mentions", "Mentions of you", "", true),
    Opt::switch("dms", "Direct messages", "", true),
    Opt::switch("friends", "Friends in servers", "", false),
];

/// The longest body shown.
const LONGEST: usize = 200;

struct Shared {
    host: Host,
    options: Options,
    /// Whether the log says that an own message met the rules.
    said: AtomicBool,
}

impl Shared {
    fn event(&self, event: &Event<'_>) {
        let Ok(events) = self.host.events() else { return };
        let on = |id: &str| self.options.on(id);
        let rules = Rules { mentions: on("mentions"), dms: on("dms"), friends: on("friends") };
        let Some(message) = rules.message(events, event) else { return };
        if event.user == event.account {
            // The account's own messages never notify; saying so once shows
            // the rules ran.
            if !self.said.swap(true, Ordering::AcqRel) {
                self.host.log(LogLevel::INFO, "your own message is never notified");
            }
            return;
        }
        let title = pings::title(&message, &pings::place(events, event));
        if let Err(status) = events.notify(&title, &pings::said(&message, LONGEST), "", 0) {
            self.host.log(LogLevel::WARN, &format!("could not show a notification: status {status}"));
        }
    }
}

struct PingNotifications {
    shared: Arc<Shared>,
}

impl Plugin for PingNotifications {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { shared: Arc::new(Shared { host, options: Options::load(host, OPTIONS)?, said: AtomicBool::new(false) }) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish("PingNotifications", "Notifies you of mentions, direct messages and friends.")?;
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_setting), user)? };
        let events = Arc::clone(shared);
        shared.host.events()?.subscribe(event_bit(EVENT_MESSAGE_CREATE), move |event| events.event(event))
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
        if let Ok(id) = unsafe { id.as_str() } {
            let _ = shared.options.handle(id, value);
        }
    });
}

export_plugin! {
    type: PingNotifications,
    id: "protonncord.ping-notifications",
    name: "PingNotifications",
    version: "0.1.0",
    capabilities: ["events", "settings", "storage"]
}
