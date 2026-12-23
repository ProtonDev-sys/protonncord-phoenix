//! CustomIdle: Equicord's plugin of the same name for Phoenix. Discord
//! shows you as idle after the time you choose without input, rather than
//! its own ten minutes, or never.

use protoncord_phoenix_api::{
    Client, Host, LogLevel, PcStr, Plugin, Settings, SettingsItem, Status, TWEAK_CUSTOM_IDLE, export_plugin,
};
use std::{
    ffi::c_void,
    sync::{Mutex, PoisonError},
};

/// The times the dropdown has, in minutes: from Phoenix's own to never.
const TIMES: [u32; 10] = [10, 15, 30, 45, 60, 120, 240, 480, 1440, NEVER];
const NEVER: u32 = 0;
/// What is chosen at first: later than Phoenix's own, so that switching the
/// plugin on is enough.
const FIRST: u32 = 30;

/// Where the time is kept: the minutes, and whether it is never, as when
/// they were a field and a switch.
const NAMESPACE: &str = "options";
const MINUTES: &str = "minutes";
const NO_TIME: &str = "never";

/// The time kept, of what was read of it.
fn kept(minutes: Option<&[u8]>, never: Option<&[u8]>) -> u32 {
    if never == Some(&[1]) {
        return NEVER;
    }
    let text = minutes.and_then(|minutes| std::str::from_utf8(minutes).ok());
    text.and_then(|text| text.trim().parse::<u32>().ok()).map_or(FIRST, |minutes| minutes.clamp(10, 1440))
}

/// The dropdown's times: one typed when it was a field is among them for as
/// long as it is chosen.
fn times(chosen: u32) -> Vec<u32> {
    let mut times = TIMES.to_vec();
    if !times.contains(&chosen) {
        let at = times.iter().position(|&time| time > chosen).unwrap_or(times.len() - 1);
        times.insert(at, chosen);
    }
    times
}

/// A time as the dropdown says it.
fn said(minutes: u32) -> String {
    let count = |number: u32, what: &str| format!("{number} {what}{}", if number == 1 { "" } else { "s" });
    match minutes {
        NEVER => "Never".to_owned(),
        1440 => "1 day".to_owned(),
        minutes if minutes.is_multiple_of(60) => count(minutes / 60, "hour"),
        minutes => count(minutes, "minute"),
    }
}

struct CustomIdle {
    host: Host,
    client: Client,
    settings: Settings,
    /// The time chosen, in minutes, or [`NEVER`].
    chosen: Mutex<u32>,
}

impl CustomIdle {
    fn chosen(&self) -> u32 {
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(host: Host) -> Result<u32, Status> {
        let read = host.storage()?.begin_read(NAMESPACE)?;
        Ok(kept(read.get(MINUTES)?.as_deref(), read.get(NO_TIME)?.as_deref()))
    }

    fn save(&self, time: u32) -> Result<(), Status> {
        let mut write = self.host.storage()?.begin_write(NAMESPACE)?;
        write.put(NO_TIME, [u8::from(time == NEVER)])?;
        if time != NEVER {
            write.put(MINUTES, time.to_string())?;
        }
        write.commit()
    }

    fn apply(&self) -> Result<(), Status> {
        self.client.set(TWEAK_CUSTOM_IDLE, &self.chosen().to_string())
    }

    fn publish(&self, problem: &str) {
        let chosen = self.chosen();
        let times = times(chosen);
        let names: Vec<String> = times.iter().map(|&time| said(time)).collect();
        let options: Vec<&str> = names.iter().map(String::as_str).collect();
        let at = times.iter().position(|&time| time == chosen).unwrap_or(0);
        let mut items = vec![SettingsItem::Choice { id: "after", title: "Go idle after", subtitle: "", options: &options, chosen: at }];
        if !problem.is_empty() {
            items.push(SettingsItem::Text { title: "Could not do that", subtitle: problem });
        }
        let _ = self.settings.set_items(&items);
    }

    /// The `at`th time of the dropdown was picked.
    fn pick(&self, at: usize) {
        let Some(&time) = times(self.chosen()).get(at) else { return };
        if let Err(status) = self.save(time) {
            self.host.log(LogLevel::WARN, &format!("could not keep the time: status {status}"));
            self.publish("The time could not be saved.");
            return;
        }
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner) = time;
        self.publish(if self.apply().is_ok() { "" } else { "Could not change when you go idle." });
    }
}

impl Plugin for CustomIdle {
    fn new(host: Host) -> Result<Self, Status> {
        Ok(Self { host, client: host.client()?, settings: host.settings()?, chosen: Mutex::new(Self::read(host)?) })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.settings.publish_page("CustomIdle", "Choose when Discord shows you as idle, or never.")?;
        self.publish("");
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.settings.set_handler(Some(on_event), (self as *mut Self).cast())? };
        // A build whose idle timer the host does not know leaves the plugin
        // nothing to do: the page then says it needs an update.
        self.apply()
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<CustomIdle>() };
        if (unsafe { id.as_str() }).is_ok_and(|id| id == "after") {
            plugin.pick(usize::from(value));
        }
    });
}

export_plugin! {
    type: CustomIdle,
    id: "protonncord.custom-idle",
    name: "CustomIdle",
    version: "0.1.0",
    capabilities: ["client", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_kept_before_the_dropdown_is_still_chosen() {
        assert_eq!(kept(None, None), FIRST);
        assert_eq!(kept(Some(b"25"), Some(&[0])), 25);
        assert_eq!(kept(Some(b"25"), Some(&[1])), NEVER);
        assert_eq!(kept(Some(b"5000"), None), 1440);
        assert_eq!(kept(Some(b"soon"), None), FIRST);
        assert_eq!(times(30), TIMES);
        assert_eq!(times(NEVER), TIMES);
        assert_eq!(times(25)[..4], [10, 15, 25, 30]);
        assert_eq!(times(1000)[7..], [480, 1000, 1440, NEVER]);
    }

    #[test]
    fn times_are_said_as_people_do() {
        let said: Vec<String> = TIMES.into_iter().map(said).collect();
        assert_eq!(said[..5], ["10 minutes", "15 minutes", "30 minutes", "45 minutes", "1 hour"]);
        assert_eq!(said[5..], ["2 hours", "4 hours", "8 hours", "1 day", "Never"]);
        assert_eq!(super::said(90), "90 minutes");
    }
}
