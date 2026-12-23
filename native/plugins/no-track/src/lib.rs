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
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

const NAMESPACE: &str = "settings";
const DESCRIPTION: &str = "Removes what Discord collects from its analytics and performance reports.";

/// The switches' IDs and titles; `METRICS` is the second's place.
const OPTIONS: [(&str, &str); 2] = [("analytics", "Analytics"), ("metrics", "Performance metrics")];
const METRICS: usize = 1;

struct NoTrack {
    host: Host,
    settings: Settings,
    requests: Requests,
    /// Which of `OPTIONS` are on, by index.
    on: Mutex<[bool; 2]>,
    /// This build's metrics cannot be stopped, so there is no switch for
    /// them: the analytics are removed all the same.
    no_metrics: AtomicBool,
}

impl NoTrack {
    /// Removes what the option at `index` is for, or stops doing so.
    fn apply(&self, index: usize, on: bool) -> Result<(), Status> {
        if index == METRICS {
            self.requests.set_flags(if on { REQUESTS_NO_METRICS } else { 0 })
        } else {
            self.requests.set_rules(if on { &[("/science", REQUEST_EMPTY)] } else { &[] })
        }
    }

    fn publish(&self, on: [bool; 2], error: &str) -> Result<(), Status> {
        let shown = if self.no_metrics.load(Ordering::Relaxed) { METRICS } else { OPTIONS.len() };
        let mut items: Vec<SettingsItem<'_>> = OPTIONS[..shown]
            .iter()
            .zip(on)
            .map(|(&(id, title), checked)| SettingsItem::Switch { id, title, subtitle: "", checked })
            .collect();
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
        let Some(index) = OPTIONS.iter().position(|(own, _)| *own == id) else { return };
        let mut on = self.on.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = *on;
        next[index] = value;
        if self.apply(index, value).and_then(|()| self.save(next)).is_ok() {
            *on = next;
            let _ = self.publish(next, "");
        } else {
            let _ = self.apply(index, on[index]);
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
        Ok(Self {
            host,
            settings: host.settings()?,
            requests: host.requests()?,
            on: Mutex::new(on),
            no_metrics: AtomicBool::new(false),
        })
    }

    fn start(&mut self) -> Result<(), Status> {
        let on = *self.on.lock().unwrap_or_else(PoisonError::into_inner);
        self.settings.publish_page("NoTrack", DESCRIPTION)?;
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_action), (self as *mut Self).cast())? };
        self.apply(0, on[0])?;
        match self.apply(METRICS, on[METRICS]) {
            Err(UNSUPPORTED) => self.no_metrics.store(true, Ordering::Relaxed),
            result => result?,
        }
        self.publish(on, "")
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
