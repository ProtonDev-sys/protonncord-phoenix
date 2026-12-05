//! IgnoreActivities: Vencord's plugin of the same name for Phoenix. Chosen
//! games and activities are left out of the presence Phoenix sends, so
//! others do not see them; Phoenix itself still knows about them.
//!
//! An activity is hidden by its type (all Playing, Streaming, Listening,
//! Watching or Competing activities), or by its name or application ID,
//! listed on the page. The page lists the activities Phoenix sends now,
//! each with a switch that adds it to the list or takes it off. The custom
//! status is never hidden.

use protoncord_phoenix_api::{
    Host, LogLevel, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options, Row},
};
use protonncord_plugin_kit::presence::{self, COMPETING, CUSTOM_STATUS, LISTENING, PLAYING, STREAMING, WATCHING};
use serde_json::Value;
use std::{
    ffi::c_void,
    sync::{Arc, Mutex, PoisonError},
};

const TITLE: &str = "IgnoreActivities";
const DESCRIPTION: &str = "Hides chosen games and activities from your status.";
const NAMES: &str = "names";
/// The ID of the switch for the n-th activity listed.
const SEEN: &str = "seen.";

/// Each type's switch, and the type.
const TYPES: &[(&str, u64)] =
    &[("playing", PLAYING), ("streaming", STREAMING), ("listening", LISTENING), ("watching", WATCHING), ("competing", COMPETING)];

const OPTIONS: &[Opt] = &[
    Opt::section("Hide every activity of a type", ""),
    Opt::switch("playing", "Playing", "Games and other programs", false),
    Opt::switch("streaming", "Streaming", "", false),
    Opt::switch("listening", "Listening", "Spotify and other music", false),
    Opt::switch("watching", "Watching", "", false),
    Opt::switch("competing", "Competing", "", false),
    Opt::section("Hide by name", ""),
    Opt::text(NAMES, "Hidden activities", "Names or application IDs, separated by commas", ""),
];

/// The names and IDs listed, as typed.
fn listed(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

fn application(activity: &Value) -> Option<&str> {
    activity.get("application_id").and_then(Value::as_str)
}

/// Whether `activity` is in the list, by its name (ignoring case) or its
/// application ID.
fn is_listed(activity: &Value, list: &[String]) -> bool {
    let name = presence::name(activity);
    list.iter().any(|entry| entry.eq_ignore_ascii_case(name) || Some(entry.as_str()) == application(activity))
}

/// Whether to leave `activity` out, given the types hidden and the list.
fn hidden(activity: &Value, types: &[u64], list: &[String]) -> bool {
    let kind = presence::kind(activity);
    kind != CUSTOM_STATUS && (types.contains(&kind) || is_listed(activity, list))
}

/// `list` with `name` in it or out of it, as the option's text.
fn with(list: &[String], name: &str, hide: bool) -> String {
    let mut list: Vec<String> = list.iter().filter(|entry| !entry.eq_ignore_ascii_case(name)).cloned().collect();
    if hide {
        list.push(name.to_owned());
    }
    list.join(", ")
}

fn kind_name(kind: u64) -> &'static str {
    match kind {
        PLAYING => "Playing",
        STREAMING => "Streaming",
        LISTENING => "Listening",
        WATCHING => "Watching",
        COMPETING => "Competing",
        _ => "Other",
    }
}

/// An activity Phoenix sent, for the page: its name, type and whether it
/// was left out.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    name: String,
    kind: u64,
    hidden: bool,
}

struct Shared {
    host: Host,
    options: Options,
    /// The activities of the last presence, and those the page shows.
    seen: Mutex<(Vec<Seen>, Option<Vec<Seen>>)>,
}

impl Shared {
    fn types(&self) -> Vec<u64> {
        TYPES.iter().filter(|(id, _)| self.options.on(id)).map(|&(_, kind)| kind).collect()
    }

    /// The hook: the presence without the hidden activities.
    fn filter(&self, json: &str) -> Option<String> {
        let (types, list) = (self.types(), listed(&self.options.text(NAMES)));
        let mut activities = presence::activities(json);
        let seen: Vec<Seen> = activities
            .iter()
            .filter(|activity| presence::kind(activity) != CUSTOM_STATUS)
            .map(|activity| Seen {
                name: presence::name(activity).to_owned(),
                kind: presence::kind(activity),
                hidden: hidden(activity, &types, &list),
            })
            .collect();
        // The page is published by the timer, off the hook, which must be
        // quick.
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).0 = seen;
        let before = activities.len();
        activities.retain(|activity| !hidden(activity, &types, &list));
        (activities.len() != before).then(|| presence::answer(activities))
    }

    /// Publishes the activities Phoenix sends now, each with its switch.
    fn show(&self) {
        let seen = {
            let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            seen.1 = Some(seen.0.clone());
            seen.0.clone()
        };
        let mut rows =
            vec![Row::Section { title: "Your activities now".into(), subtitle: "Switch one off to hide it by name".into() }];
        if seen.is_empty() {
            rows.push(Row::Text { title: "None".into(), subtitle: "Phoenix sends no game or other activity".into() });
        }
        for (index, activity) in seen.iter().enumerate() {
            rows.push(Row::Switch {
                id: format!("{SEEN}{index}"),
                title: activity.name.clone(),
                subtitle: format!("{}{}", kind_name(activity.kind), if activity.hidden { ", hidden" } else { "" }),
                checked: !activity.hidden,
            });
        }
        let _ = self.options.set_extra(rows);
    }

    fn show_if_changed(&self) {
        let changed = {
            let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            seen.1.as_ref() != Some(&seen.0)
        };
        if changed {
            self.show();
        }
    }

    /// Sends the presence again, now with what the options hide.
    fn resend(&self) {
        if let Ok(presence) = self.host.presence() {
            let _ = presence.refresh();
        }
    }

    fn event(&self, id: &str, value: u8) {
        if let Some(index) = id.strip_prefix(SEEN).and_then(|index| index.parse::<usize>().ok()) {
            let name = self.seen.lock().unwrap_or_else(PoisonError::into_inner).1.as_ref().and_then(|seen| seen.get(index).cloned());
            let Some(activity) = name else { return };
            let text = with(&listed(&self.options.text(NAMES)), &activity.name, value == 0);
            if self.options.set_text(NAMES, &text).unwrap_or(false) {
                self.host.log(LogLevel::INFO, &format!("{} activities are hidden by name", listed(&text).len()));
                self.resend();
            }
            return;
        }
        if self.options.handle(id, value).unwrap_or(false) {
            self.host.log(LogLevel::INFO, "the activities hidden changed");
            self.resend();
        }
    }
}

struct IgnoreActivities {
    shared: Arc<Shared>,
    timer: Option<protoncord_phoenix_api::TaskHandle>,
}

impl Plugin for IgnoreActivities {
    fn new(host: Host) -> Result<Self, Status> {
        let shared = Shared { host, options: Options::load(host, OPTIONS)?, seen: Mutex::new((Vec::new(), None)) };
        Ok(Self { shared: Arc::new(shared), timer: None })
    }

    fn start(&mut self) -> Result<(), Status> {
        let shared = &self.shared;
        shared.options.publish(TITLE, DESCRIPTION)?;
        shared.show();
        let user = (&raw const self.shared).cast_mut().cast();
        // SAFETY: the plugin instance, and the Arc in it, outlive the
        // registration; the host drains events before dropping it.
        unsafe { shared.options.settings().set_handler(Some(on_event), user)? };
        let hook = Arc::clone(shared);
        shared.host.presence()?.set(move |sent| hook.filter(sent.json))?;
        // The page follows the activities Phoenix sends.
        let watcher = Arc::clone(shared);
        self.timer = Some(shared.host.tasks()?.every(
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(2),
            move || {
                watcher.show_if_changed();
                protoncord_phoenix_api::TimerAction::Continue
            },
        )?);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Status> {
        self.timer = None;
        Ok(())
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, id: PcStr, _channel: u64, value: u8) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: the user pointer is the plugin's `Arc<Shared>`.
        let shared = unsafe { &*user.cast::<Arc<Shared>>() };
        if let Ok(id) = unsafe { id.as_str() } {
            shared.event(id, value);
        }
    });
}

export_plugin! {
    type: IgnoreActivities,
    id: "protonncord.ignore-activities",
    name: "IgnoreActivities",
    version: "0.1.0",
    capabilities: ["presence", "settings", "storage", "desktop", "tasks"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hides_by_type_name_or_application_but_never_the_custom_status() {
        let list = listed(" Probe Game, 1234 ,,");
        assert_eq!(list, ["Probe Game", "1234"]);
        assert!(hidden(&json!({"name": "probe game", "type": 0}), &[], &list));
        assert!(hidden(&json!({"name": "Other", "type": 0, "application_id": "1234"}), &[], &list));
        assert!(!hidden(&json!({"name": "Other", "type": 0}), &[], &list));
        assert!(hidden(&json!({"name": "Spotify", "type": 2}), &[LISTENING], &[]));
        assert!(!hidden(&json!({"name": "Probe Game", "type": 4}), &[CUSTOM_STATUS], &list));
    }

    #[test]
    fn a_switch_adds_a_name_or_takes_it_off() {
        let list = listed("Chess, Probe Game");
        assert_eq!(with(&list, "probe game", false), "Chess");
        assert_eq!(with(&list, "Tetris", true), "Chess, Probe Game, Tetris");
        assert_eq!(with(&list, "Chess", true), "Probe Game, Chess");
    }

    #[test]
    fn the_manifest_matches_the_published_page() {
        let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
        assert_eq!(manifest["description"], DESCRIPTION);
        assert_eq!(manifest["settings"]["description"], DESCRIPTION);
        let items = manifest["settings"]["items"].as_array().unwrap();
        for (index, (id, _)) in TYPES.iter().enumerate() {
            assert_eq!(items[index + 1]["id"], *id);
        }
        assert_eq!(items[7]["id"], "names.change");
        assert_eq!(manifest["capabilities"], json!(["presence", "settings", "storage", "desktop", "tasks"]));
    }
}
