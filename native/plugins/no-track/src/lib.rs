//! NoTrack: Vencord's plugin of the same name for Phoenix. Discord's
//! analytics ("science") reports still go out, but with their events
//! removed, and Discord records no performance metrics, so its metrics
//! reports are empty.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, REQUEST_EMPTY, REQUESTS_NO_METRICS, Requests, Settings, SettingsItem, Status,
    UNSUPPORTED, export_plugin,
};
use std::{
    ffi::c_void,
    sync::{Mutex, PoisonError},
};

const NAMESPACE: &str = "settings";

struct Toggle {
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
}

const OPTIONS: [Toggle; 2] = [
    Toggle {
        id: "analytics",
        title: "Analytics",
        subtitle: "What you click, open and use",
    },
    Toggle {
        id: "metrics",
        title: "Performance metrics",
        subtitle: "Timings and error counts",
    },
];

struct NoTrack {
    host: Host,
    settings: Settings,
    requests: Requests,
    /// Which of `OPTIONS` are on, by index.
    on: Mutex<[bool; 2]>,
}

impl NoTrack {
    fn apply(&self, [analytics, metrics]: [bool; 2]) -> Result<(), Status> {
        let rules: &[(&str, u32)] = if analytics { &[("/science", REQUEST_EMPTY)] } else { &[] };
        self.requests.set_rules(rules)?;
        self.requests.set_flags(if metrics { REQUESTS_NO_METRICS } else { 0 })
    }

    fn publish(&self, on: [bool; 2], error: &str) -> Result<(), Status> {
        let mut items = vec![SettingsItem::Section { title: "What is removed", subtitle: "" }];
        items.extend(OPTIONS.iter().zip(on).map(|(option, checked)| SettingsItem::Switch {
            id: option.id,
            title: option.title,
            subtitle: option.subtitle,
            checked,
        }));
        if !error.is_empty() {
            items.push(SettingsItem::Text { title: "NoTrack", subtitle: error });
        }
        self.settings.set_items(&items)
    }

    fn save(&self, on: [bool; 2]) -> Result<(), Status> {
        let mut tx = self.host.storage()?.begin_write(NAMESPACE)?;
        tx.put(b"on", on.map(u8::from))?;
        tx.commit()
    }

    fn toggle(&self, id: &str, value: bool) {
        let Some(index) = OPTIONS.iter().position(|option| option.id == id) else { return };
        let mut on = self.on.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = *on;
        next[index] = value;
        if self.apply(next).and_then(|()| self.save(next)).is_ok() {
            *on = next;
            let _ = self.publish(next, "");
        } else {
            let _ = self.apply(*on);
            let _ = self.publish(*on, "Could not change this setting.");
        }
    }
}

impl Plugin for NoTrack {
    fn new(host: Host) -> Result<Self, Status> {
        let stored = host.storage()?.begin_read(NAMESPACE)?.get(b"on")?;
        let on = match stored.as_deref() {
            Some([analytics, metrics]) => [*analytics != 0, *metrics != 0],
            _ => [true, true],
        };
        Ok(Self { host, settings: host.settings()?, requests: host.requests()?, on: Mutex::new(on) })
    }

    fn start(&mut self) -> Result<(), Status> {
        let on = *self.on.lock().unwrap_or_else(PoisonError::into_inner);
        self.settings.publish_page("NoTrack", "Removes what Discord collects from the reports it sends.")?;
        self.publish(on, "")?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_action), (self as *mut Self).cast())? };
        match self.apply(on) {
            Err(UNSUPPORTED) => self.publish(on, "This Phoenix build cannot stop performance metrics."),
            result => result,
        }
    }
}

unsafe extern "C" fn on_action(user: *mut c_void, id: PcStr, _: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<NoTrack>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.toggle(id, value != 0);
        }
    });
}

export_plugin! {
    type: NoTrack,
    id: "protonncord.no-track",
    name: "NoTrack",
    version: "0.1.0",
    capabilities: ["requests", "settings", "storage"]
}
