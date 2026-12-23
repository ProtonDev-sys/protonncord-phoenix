//! CustomRPC: Vencord's plugin of the same name for Phoenix. Adds an
//! activity of your own to what your profile shows, such as "Playing
//! Something", with two lines of text, a time, buttons and pictures.

mod activity;

use activity::Made;
use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::{
    local_clock, presence,
    saved::{ON, Saved, table, take_over},
};
use std::{
    ffi::c_void,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const TITLE: &str = "CustomRPC";
/// Without that setting Discord hides every activity, this one too.
const DESCRIPTION: &str = "Adds an activity of your own, seen while Activity Privacy shares your activity.";
/// The choices of the time an activity shows.
const TIMES: &[&str] = &["None", "Elapsed", "Time of day"];

const OPTIONS: &[Opt] = &[
    Opt::choice("type", "Type", "", &["Playing", "Listening", "Watching", "Competing", "Streaming"], "Playing"),
    Opt::only("type", "Streaming"),
    Opt::field("stream", "Stream link", "twitch.tv/… or youtube.com/…", ""),
    // `on` is the switch the page had for what the plugin's own does. It
    // shows only for someone who had it off, until they put it on.
    Opt::only("on", "off"),
    Opt::switch("on", "Show the activity", "", true),
    Opt::only("on", "on"),
    Opt::text("name", "Name", "", "ProtonnCord"),
    Opt::text("details", "First line", "", ""),
    Opt::text("state", "Second line", "", ""),
    Opt::choice("time", "Time", "", TIMES, "Elapsed"),
    Opt::table("buttons", "Buttons", &["Label", "https://…"]),
    Opt::switch("pictures", "Pictures", "", false),
    Opt::only("pictures", "on"),
    Opt::field("large", "Large picture", "Link to a picture on Discord", ""),
    Opt::text("large_text", "Its text", "", ""),
    Opt::field("small", "Small picture", "Link to a picture on Discord", ""),
    Opt::text("small_text", "Its text", "", ""),
    Opt::field("app", "Application", "Its ID, for a picture of its own", ""),
];

/// Keeps what was set before the page had these rows: the time was a
/// switch, a button one line of text, and pictures had no switch.
fn take_over_rows(host: Host) {
    take_over(host, "time", &["elapsed"], time_before);
    take_over(host, "buttons", &["button1", "button2"], buttons_before);
    take_over(host, "pictures", &["large", "small", "app"], pictures_before);
}

fn time_before(old: &Saved) -> Vec<(&'static str, String)> {
    if old.on("elapsed") == Some(false) { vec![("time", TIMES[0].to_owned())] } else { Vec::new() }
}

fn buttons_before(old: &Saved) -> Vec<(&'static str, String)> {
    let buttons: Vec<[String; 2]> = ["button1", "button2"].iter().filter_map(|id| activity::button_of(old.text(id)?)).collect();
    table("buttons", &buttons)
}

fn pictures_before(old: &Saved) -> Vec<(&'static str, String)> {
    let picture = |id: &&str| old.text(id).is_some_and(|link| !link.trim().is_empty());
    if ["large", "small", "app"].iter().any(picture) { vec![("pictures", ON.to_owned())] } else { Vec::new() }
}

/// The time now, in milliseconds since 1970.
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64)
}

/// When the local day began, given the time now and the clock's. Midnight
/// is on a whole minute, whichever moment the two were read at.
fn midnight(now: u64, (hours, minutes, seconds): (u32, u32, u32)) -> u64 {
    let began = (now / 1000).saturating_sub(u64::from(hours * 3600 + minutes * 60 + seconds));
    (began + 30) / 60 * 60_000
}

struct CustomRpc {
    host: Host,
    options: Arc<Options>,
    started: u64,
}

impl CustomRpc {
    fn made(options: &Options, started: u64) -> Made {
        if !options.on("on") {
            return Made::default();
        }
        let since = match options.text("time").as_str() {
            "Elapsed" => Some(started),
            "Time of day" => Some(midnight(now(), local_clock())),
            _ => None,
        };
        activity::make(|id| options.text(id), &options.rows("buttons"), since, options.on("pictures"))
    }

    fn event(&self, id: &str, value: u8) {
        if self.options.handle(id, value).unwrap_or(false) {
            let made = Self::made(&self.options, self.started);
            self.options.set_notice(made.problem.unwrap_or(""));
            if let Ok(presence) = self.host.presence() {
                let _ = presence.refresh();
            }
        }
    }
}

impl Plugin for CustomRpc {
    fn new(host: Host) -> Result<Self, Status> {
        take_over_rows(host);
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), started: now() })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish(TITLE, DESCRIPTION)?;
        if let Some(problem) = Self::made(&self.options, self.started).problem {
            self.options.set_notice(problem);
        }
        // SAFETY: the plugin instance outlives the registration; the host
        // drains events before dropping it.
        unsafe { self.options.settings().set_handler(Some(on_event), (self as *mut Self).cast())? };
        let options = Arc::clone(&self.options);
        let started = self.started;
        self.host.presence()?.set(move |sent| {
            let added = Self::made(&options, started).activity?;
            presence::edit(sent.json, |activities| {
                activities.push(added);
                true
            })
        })
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin instance.
        let plugin = unsafe { &*user.cast::<CustomRpc>() };
        if let Ok(id) = unsafe { id.as_str() } {
            plugin.event(id, value);
        }
    });
}

export_plugin! {
    type: CustomRpc,
    id: "protonncord.custom-rpc",
    name: "CustomRPC",
    version: "0.1.0",
    capabilities: ["presence", "settings", "storage"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn what_was_set_before_stays() {
        let old = Saved::of(&[("elapsed", &[0]), ("button1", b"Listen here https://example.org/a"), ("large", b"cover")]);
        assert_eq!(time_before(&old), [("time", "None".to_owned())]);
        assert_eq!(buttons_before(&old), [("buttons", "Listen here\u{1f}https://example.org/a".to_owned())]);
        assert_eq!(pictures_before(&old), [("pictures", ON.to_owned())]);
        let none = Saved::of(&[("elapsed", &[1]), ("button2", b""), ("small", b" ")]);
        assert_eq!((time_before(&none), buttons_before(&none), pictures_before(&none)), (vec![], vec![], vec![]));
    }

    #[test]
    fn midnight_is_a_whole_minute() {
        // 2026-12-23 14:02:10.900 where the clock is an hour ahead of UTC.
        let midnight = midnight(1_798_030_930_900, (14, 2, 10));
        assert_eq!(midnight, 1_797_980_400_000);
        assert_eq!(super::midnight(1_798_030_931_001, (14, 2, 10)), midnight, "the clock read a moment before");
    }

    #[test]
    fn the_manifests_page_is_the_first_one_shown() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let ids: Vec<&str> = manifest["settings"]["items"].as_array().unwrap().iter().filter_map(|item| item["id"].as_str()).collect();
        assert_eq!(ids, ["type", "name", "details", "state", "time", "buttons", "pictures"]);
        assert_eq!(manifest["settings"]["items"][4]["options"], json!(TIMES));
    }
}
