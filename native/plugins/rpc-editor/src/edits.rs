//! What is changed about an activity.

use protonncord_plugin_kit::{
    known::{Known, List, Setting},
    presence::{self, STREAMING, kind_named},
};
use serde_json::{Map, Value, json};

/// The most activities kept that have no edit.
pub const RECENT: usize = 8;

/// The text an edit can replace besides the name: what Discord calls it,
/// and whether it is one of the activity's `assets`.
pub const FIELDS: [(&str, bool); 6] = [
    ("details", false),
    ("state", false),
    ("large_image", true),
    ("large_text", true),
    ("small_image", true),
    ("small_text", true),
];

/// What an activity is shown as. Text left empty is the activity's own;
/// `null` takes it away, and `:name:`, `:details:`, `:state:` and the
/// pictures' the same way put in the activity's own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    pub on: bool,
    /// The type to show it as; `None` keeps its own.
    pub kind: Option<u64>,
    pub name: String,
    /// `FIELDS`' text, in its order.
    pub fields: [String; FIELDS.len()],
    pub stream: String,
    /// The activity's own lines are left out, not those typed.
    pub no_lines: bool,
    pub no_images: bool,
    pub no_time: bool,
}

impl Setting for Edit {
    fn read(saved: &Value) -> Self {
        let text = |key: &str| saved.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let on = |key: &str| saved.get(key).and_then(Value::as_bool).unwrap_or(false);
        Self {
            on: on("on"),
            kind: saved.get("type").and_then(Value::as_u64),
            name: text("name"),
            fields: FIELDS.map(|(key, _)| text(key)),
            stream: text("stream"),
            no_lines: on("no_lines"),
            no_images: on("no_images"),
            no_time: on("no_time"),
        }
    }

    fn saved(&self) -> Value {
        if !self.is_set() {
            return Value::Null;
        }
        let mut saved = json!({
            "on": self.on,
            "type": self.kind,
            "name": self.name,
            "stream": self.stream,
            "no_lines": self.no_lines,
            "no_images": self.no_images,
            "no_time": self.no_time,
        });
        for ((key, _), text) in FIELDS.iter().zip(&self.fields) {
            saved[*key] = json!(text);
        }
        saved
    }
}

/// The edits of an `edits.json`, which held them before the page did. Each
/// named its activity by its application ID or its name. What cannot be
/// read of the file is left out.
pub fn from_file(text: &str) -> List<Edit> {
    let mut edits: Vec<(&str, Edit)> = Vec::new();
    let file: Value = serde_json::from_str(text).unwrap_or_default();
    for app in file.get("apps").and_then(Value::as_array).into_iter().flatten() {
        let named = app.get("app").and_then(Value::as_str).unwrap_or_default();
        let mut edit = Edit::read(app);
        edit.on = app.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        edit.kind = match app.get("type") {
            Some(Value::String(word)) => kind_named(word),
            Some(number) => number.as_u64().filter(|number| matches!(number, 0..=3 | 5)),
            None => None,
        };
        if edit.fields[0].trim() == "null" && edit.fields[1].trim() == "null" {
            edit.no_lines = true;
            edit.fields[0].clear();
            edit.fields[1].clear();
        }
        for text in edit.fields.iter_mut().filter(|text| !text.is_empty() && text.trim().is_empty()) {
            // A space took the text away as well.
            "null".clone_into(text);
        }
        // The file began with an edit of nothing.
        if edit == (Edit { on: edit.on, ..Edit::default() }) {
            continue;
        }
        // Of two for the same activity the last won, unless it was off.
        match edits.iter_mut().find(|(own, _)| own.trim().eq_ignore_ascii_case(named.trim())) {
            Some((_, before)) if edit.on || !before.on => *before = edit,
            Some(_) => {}
            None => edits.push((named, edit)),
        }
    }
    let mut list = List::new(RECENT);
    for (named, edit) in edits.into_iter().rev() {
        list.set(named, edit);
    }
    list
}

/// Changes the activities that have an edit. Returns whether any changed.
pub fn apply(list: &List<Edit>, activities: &mut [Value]) -> bool {
    let mut changed = false;
    for activity in activities {
        let Some(Known { setting: edit, .. }) = list.find(activity).filter(|known| known.setting.on) else { continue };
        let original = activity.clone();
        edit.apply(&original, activity);
        changed |= *activity != original;
    }
    changed
}

impl Edit {
    fn apply(&self, original: &Value, activity: &mut Value) {
        let Some(top) = activity.as_object_mut() else { return };
        let kind = self.kind.unwrap_or_else(|| presence::kind(original));
        if self.kind.is_some() {
            top.insert("type".into(), kind.into());
        }
        if let Some(name) = filled(&self.name, original).filter(|name| !name.trim().is_empty()) {
            top.insert("name".into(), name.into());
        }
        if kind == STREAMING
            && let Some(link) = presence::stream_link(&self.stream)
        {
            top.insert("url".into(), link.into());
        }
        if self.no_lines {
            top.remove("details");
            top.remove("state");
        }
        let mut assets = top.get("assets").and_then(Value::as_object).cloned().unwrap_or_default();
        for ((key, in_assets), text) in FIELDS.iter().zip(&self.fields) {
            if text.trim().is_empty() {
                continue;
            }
            let place: &mut Map<String, Value> = if *in_assets { &mut assets } else { &mut *top };
            let text = if key.ends_with("_image") { &presence::picture(text) } else { text };
            match filled(text, original).filter(|value| !value.trim().is_empty()) {
                Some(value) => place.insert((*key).into(), value.into()),
                None => place.remove(*key),
            };
        }
        if assets.is_empty() || self.no_images {
            top.remove("assets");
        } else {
            top.insert("assets".into(), Value::Object(assets));
        }
        if self.no_time {
            top.remove("timestamps");
        }
    }
}

/// The text of one of an activity's own `FIELDS`.
pub fn own<'a>(activity: &'a Value, (key, in_assets): (&str, bool)) -> &'a str {
    let place = if in_assets { activity.get("assets") } else { Some(activity) };
    place.and_then(|place| place.get(key)).and_then(Value::as_str).unwrap_or_default()
}

/// Text with the original's `:name:`, `:details:` and the rest filled in,
/// as long as Discord takes it; `None` for `null`, which takes it away.
fn filled(text: &str, original: &Value) -> Option<String> {
    if text.trim() == "null" {
        return None;
    }
    let mut text = text.replace(":name:", presence::name(original));
    for field in FIELDS {
        text = text.replace(&format!(":{}:", field.0), own(original, field));
    }
    // A picture's place on Discord is longer than a line of text.
    let most = if text.starts_with("mp:") { 512 } else { 128 };
    Some(text.trim().chars().take(most).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits(apps: Value) -> List<Edit> {
        from_file(&json!({ "apps": apps }).to_string())
    }

    #[test]
    fn of_two_edits_of_a_file_the_last_that_was_on_is_taken() {
        let of = |first: bool, second: bool| {
            let list = edits(json!([
                { "app": "Chess", "enabled": first, "name": "one" },
                { "app": "chess", "enabled": second, "name": "two" },
            ]));
            assert_eq!(list.known.len(), 1);
            list.known[0].setting.name.clone()
        };
        assert_eq!((of(true, true), of(false, true), of(true, false), of(false, false)), ("two".into(), "two".into(), "one".into(), "two".into()));
    }

    #[test]
    fn a_file_with_nothing_in_it_is_no_edits() {
        let starter = json!([{ "app": "", "enabled": true, "type": "Playing", "name": "", "details": "", "no_time": false }]);
        assert!(edits(starter).known.is_empty());
        assert!(edits(json!([{ "app": "Chess" }, 5, { "name": "of nothing" }])).known.is_empty());
        assert!(from_file("{").known.is_empty());
        assert!(from_file("{}").known.is_empty());
    }

    #[test]
    fn changes_the_type_and_text_of_the_application_named() {
        let edits = edits(json!([{
            "app": "123456789012345678",
            "type": "Listening",
            "name": "Music for :name:",
            "details": ":state:",
            "state": "null",
            "large_text": "Cover",
        }]));
        let mut activities = vec![
            json!({"name": "Chess", "type": 0, "application_id": "123456789012345678", "state": "Winning", "timestamps": {"start": 1}}),
            json!({"name": "Other", "type": 0, "application_id": "99"}),
        ];
        assert!(apply(&edits, &mut activities));
        assert_eq!(
            activities[0],
            json!({"name": "Music for Chess", "type": 2, "application_id": "123456789012345678", "details": "Winning",
                   "assets": {"large_text": "Cover"}, "timestamps": {"start": 1}})
        );
        assert_eq!(activities[1], json!({"name": "Other", "type": 0, "application_id": "99"}));
    }

    #[test]
    fn takes_away_lines_pictures_and_time() {
        let shown = json!({"name": "Probe Game", "type": 0, "details": "a", "state": "b",
                           "assets": {"large_image": "x"}, "timestamps": {"start": 1}});
        let mut activities = vec![shown.clone()];
        let edits = edits(json!([{ "app": "probe game", "details": "null", "state": "null", "no_images": true, "no_time": true }]));
        assert!(edits.known[0].setting.no_lines);
        assert!(apply(&edits, &mut activities));
        assert_eq!(activities[0], json!({"name": "Probe Game", "type": 0}));
        // A line typed is shown where the activity's own are not.
        let mut edits = edits;
        edits.known[0].setting = Edit { on: true, no_lines: true, fields: [":details:!", "", "", "", "", ""].map(str::to_owned), ..Edit::default() };
        let mut activities = vec![shown.clone()];
        apply(&edits, &mut activities);
        assert_eq!((&activities[0]["details"], activities[0].get("state")), (&json!("a!"), None));
        // Switched off, it changes nothing.
        edits.known[0].setting.on = false;
        let mut activities = vec![shown.clone()];
        assert!(!apply(&edits, &mut activities));
        assert_eq!(activities, [shown]);
    }

    #[test]
    fn streams_only_as_streaming_and_leaves_custom_status() {
        let edits = edits(json!([
            { "app": "Game", "type": "Streaming", "stream": "twitch.tv/someone" },
            { "app": "Custom Status", "type": "Playing", "name": "x" },
        ]));
        let mut activities = vec![json!({"name": "Game", "type": 0}), json!({"name": "Custom Status", "type": 4, "state": "hi"})];
        assert!(apply(&edits, &mut activities));
        assert_eq!(activities[0], json!({"name": "Game", "type": 1, "url": "https://www.twitch.tv/someone"}));
        assert_eq!(activities[1], json!({"name": "Custom Status", "type": 4, "state": "hi"}));
    }

    #[test]
    fn a_picture_may_be_a_link_to_one_on_discord() {
        let edits = edits(json!([{ "app": "Game", "large_image": "https://cdn.discordapp.com/attachments/1/2/a.png" }]));
        let mut activities = vec![json!({"name": "Game", "type": 0})];
        apply(&edits, &mut activities);
        assert_eq!(activities[0]["assets"], json!({"large_image": "mp:attachments/1/2/a.png"}));
    }

    #[test]
    fn edits_are_read_back_as_they_were_saved() {
        let list = edits(json!([
            { "app": "x", "type": 3, "details": "d", "small_text": "s", "no_time": true, "enabled": false },
            { "app": "x", "type": "Playing", "name": "a second for the same" },
            { "app": "y", "type": "Sleeping", "name": "n" },
        ]));
        assert_eq!(list.known.len(), 2);
        assert_eq!((list.known[0].name.as_str(), list.known[0].setting.kind, list.known[0].setting.on), ("x", Some(3), false));
        assert_eq!(List::<Edit>::read(&list.saved(), RECENT).known, list.known);
    }
}
