//! CustomRPC: Vencord's plugin of the same name for Phoenix. Adds an
//! activity of your own to what your profile shows, such as "Playing
//! Something", with details, a state, images, buttons and the time since it
//! started.

use protoncord_phoenix_api::{
    Host, PcStr, Plugin, Status, export_plugin,
    options::{Opt, Options},
};
use protonncord_plugin_kit::presence::{self, STREAMING, kind_named};
use serde_json::{Map, Value, json};
use std::{
    ffi::c_void,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const OPTIONS: &[Opt] = &[
    Opt::section("Activity", ""),
    Opt::switch("on", "Show the activity", "Others see it while Activity Privacy shares your activity", true),
    Opt::text("name", "Name", "What you are playing, listening to or watching", "ProtonnCord"),
    Opt::choice("type", "Type", "", &["Playing", "Listening", "Watching", "Competing", "Streaming"], "Playing"),
    Opt::text("details", "Details", "The first line under the name", ""),
    Opt::text("state", "State", "The line under the details", ""),
    Opt::switch("elapsed", "Time elapsed", "How long since the activity started", true),
    Opt::text("stream", "Stream link", "For Streaming: a Twitch or YouTube link", ""),
    Opt::section("Images and buttons", "Images need an application of your own"),
    Opt::text("app", "Application ID", "The Discord application the images belong to", ""),
    Opt::text("large", "Large image", "One of the application's images by name", ""),
    Opt::text("large_text", "Large image text", "Shown over the large image", ""),
    Opt::text("small", "Small image", "One of the application's images by name", ""),
    Opt::text("small_text", "Small image text", "Shown over the small image", ""),
    Opt::text("button1", "First button", "Its text, a space, then its link", ""),
    Opt::text("button2", "Second button", "Its text, a space, then its link", ""),
];

/// What the options make: the activity to add, or why there is none.
#[derive(Debug, PartialEq)]
struct Made {
    activity: Option<Value>,
    problem: Option<String>,
}

/// A button's text and link from `Text https://link`.
fn button(option: &str) -> Option<(String, String)> {
    let (label, link) = option.trim().rsplit_once(char::is_whitespace)?;
    let (label, link) = (label.trim(), link.trim());
    (!label.is_empty() && label.chars().count() <= 32 && (link.starts_with("https://") || link.starts_with("http://")))
        .then(|| (label.to_owned(), link.to_owned()))
}

/// The activity the options describe, started at `started` (milliseconds
/// since 1970).
fn activity(text: impl Fn(&str) -> String, elapsed: bool, started: u64) -> Made {
    let name = text("name");
    let name = name.trim();
    if name.is_empty() {
        return Made { activity: None, problem: Some("Give the activity a name.".into()) };
    }
    let Some(kind) = kind_named(&text("type")) else {
        return Made { activity: None, problem: Some("The type is Playing, Listening, Watching, Competing or Streaming.".into()) };
    };
    let mut activity = Map::new();
    activity.insert("name".into(), json!(name.chars().take(128).collect::<String>()));
    activity.insert("type".into(), json!(kind));
    let mut problem = None;
    for key in ["details", "state"] {
        let value = text(key);
        if !value.trim().is_empty() {
            activity.insert(key.into(), json!(value.trim().chars().take(128).collect::<String>()));
        }
    }
    if kind == STREAMING {
        let link = text("stream");
        if link.starts_with("https://www.twitch.tv/") || link.starts_with("https://www.youtube.com/") {
            activity.insert("url".into(), json!(link));
        } else {
            problem = Some("Streaming shows only with a Twitch or YouTube link.".into());
        }
    }
    if elapsed {
        activity.insert("timestamps".into(), json!({ "start": started }));
    }
    let app = text("app");
    let app = app.trim();
    if !app.is_empty() {
        if app.len() >= 17 && app.bytes().all(|byte| byte.is_ascii_digit()) {
            activity.insert("application_id".into(), json!(app));
        } else {
            problem = Some("The application ID is a number of 17 or more digits.".into());
        }
    }
    let mut assets = Map::new();
    for key in ["large", "small"] {
        let image = text(key);
        if !image.trim().is_empty() {
            assets.insert(format!("{key}_image"), json!(image.trim()));
            let tip = text(&format!("{key}_text"));
            if !tip.trim().is_empty() {
                assets.insert(format!("{key}_text"), json!(tip.trim().chars().take(128).collect::<String>()));
            }
        }
    }
    if !assets.is_empty() {
        activity.insert("assets".into(), Value::Object(assets));
    }
    let mut labels = Vec::new();
    let mut links = Vec::new();
    for key in ["button1", "button2"] {
        let option = text(key);
        if option.trim().is_empty() {
            continue;
        }
        match button(&option) {
            Some((label, link)) => {
                labels.push(json!(label));
                links.push(json!(link));
            }
            None => problem = Some("A button is its text, a space, then a link starting https://.".into()),
        }
    }
    if !labels.is_empty() {
        activity.insert("buttons".into(), Value::Array(labels));
        activity.insert("metadata".into(), json!({ "button_urls": links }));
    }
    Made { activity: Some(Value::Object(activity)), problem }
}

struct CustomRpc {
    host: Host,
    options: Arc<Options>,
    started: u64,
}

impl CustomRpc {
    fn made(options: &Options, started: u64) -> Made {
        if !options.on("on") {
            return Made { activity: None, problem: None };
        }
        activity(|id| options.text(id), options.on("elapsed"), started)
    }

    fn event(&self, id: &str, value: u8) {
        if self.options.handle(id, value).unwrap_or(false) {
            let made = Self::made(&self.options, self.started);
            self.options.set_notice(made.problem.as_deref().unwrap_or(""));
            if let Ok(presence) = self.host.presence() {
                let _ = presence.refresh();
            }
        }
    }
}

impl Plugin for CustomRpc {
    fn new(host: Host) -> Result<Self, Status> {
        let started = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as u64);
        Ok(Self { host, options: Arc::new(Options::load(host, OPTIONS)?), started })
    }

    fn start(&mut self) -> Result<(), Status> {
        self.options.publish("CustomRPC", "Adds an activity of your own to your profile.")?;
        if let Some(problem) = Self::made(&self.options, self.started).problem {
            self.options.set_notice(&problem);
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
        })?;
        Ok(())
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

    fn options(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> String {
        move |id| pairs.iter().find(|(key, _)| *key == id).map(|(_, value)| value.to_string()).unwrap_or_default()
    }

    #[test]
    fn a_plain_activity_is_a_name_and_a_type() {
        let made = activity(options(&[("name", "Chess"), ("type", "Playing")]), false, 5);
        assert_eq!(made.activity, Some(json!({"name": "Chess", "type": 0})));
        assert_eq!(made.problem, None);
    }

    #[test]
    fn details_time_images_and_buttons_are_added() {
        let made = activity(
            options(&[
                ("name", "Music"),
                ("type", "listening to"),
                ("details", " A song "),
                ("app", "12345678901234567"),
                ("large", "cover"),
                ("large_text", "The cover"),
                ("button1", "Listen here https://example.org/a"),
            ]),
            true,
            1000,
        );
        let activity = made.activity.unwrap();
        assert_eq!(activity["type"], 2);
        assert_eq!(activity["details"], "A song");
        assert_eq!(activity["timestamps"]["start"], 1000);
        assert_eq!(activity["application_id"], "12345678901234567");
        assert_eq!(activity["assets"], json!({"large_image": "cover", "large_text": "The cover"}));
        assert_eq!(activity["buttons"], json!(["Listen here"]));
        assert_eq!(activity["metadata"]["button_urls"], json!(["https://example.org/a"]));
        assert_eq!(made.problem, None);
    }

    #[test]
    fn mistakes_are_said_and_left_out() {
        assert!(activity(options(&[("type", "Playing")]), false, 0).activity.is_none());
        assert!(activity(options(&[("name", "x"), ("type", "Sleeping")]), false, 0).activity.is_none());
        let made = activity(options(&[("name", "x"), ("type", "Playing"), ("button1", "nolink")]), false, 0);
        assert!(made.activity.unwrap().get("buttons").is_none());
        assert!(made.problem.is_some());
        let made = activity(options(&[("name", "x"), ("type", "Streaming"), ("stream", "https://evil.example")]), false, 0);
        assert!(made.activity.unwrap().get("url").is_none());
        assert!(made.problem.is_some());
    }
}
