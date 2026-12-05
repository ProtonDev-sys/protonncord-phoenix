//! The edits file: which activities to change, and how.

use protonncord_plugin_kit::presence::{CUSTOM_STATUS, STREAMING, kind, kind_named, name};
use serde_json::{Map, Value};

pub const FILE: &str = "edits.json";

/// Written when there is no edits file: one edit, of no application yet.
pub const STARTER: &str = r#"{
  "apps": [
    {
      "app": "",
      "enabled": true,
      "type": "Playing",
      "name": "",
      "details": "",
      "state": "",
      "large_image": "",
      "large_text": "",
      "small_image": "",
      "small_text": "",
      "stream": "",
      "no_images": false,
      "no_time": false
    }
  ]
}
"#;

/// The text fields of an edit, as the file names them, and where each goes
/// in the activity: at its top, or in its `assets`.
const FIELDS: &[(&str, bool)] = &[
    ("details", false),
    ("state", false),
    ("large_image", true),
    ("large_text", true),
    ("small_image", true),
    ("small_text", true),
];

/// One application's edit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    /// The application ID, or the activity's name, it applies to.
    pub app: String,
    pub enabled: bool,
    /// The type to show it as; `None` keeps its own.
    pub kind: Option<u64>,
    pub name: String,
    /// `FIELDS`' values, in its order.
    pub fields: Vec<String>,
    pub stream: String,
    pub no_images: bool,
    pub no_time: bool,
}

/// The edits in the file, and what in it could not be used.
#[derive(Debug, Default, PartialEq)]
pub struct Edits {
    pub list: Vec<Edit>,
    pub problem: Option<String>,
}

/// A type from the file: a word such as Listening, or Discord's number.
fn kind_of(value: &Value) -> Result<Option<u64>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(word) if word.trim().is_empty() => Ok(None),
        Value::String(word) => kind_named(word).map(Some).ok_or_else(|| format!("\"{word}\" is not a type")),
        Value::Number(number) => match number.as_u64() {
            Some(number @ (0..=3 | 5)) => Ok(Some(number)),
            _ => Err(format!("{number} is not a type")),
        },
        _ => Err("a type is a word such as Listening".into()),
    }
}

impl Edits {
    pub fn parse(text: &str) -> Self {
        let file: Value = match serde_json::from_str(text) {
            Ok(file) => file,
            Err(error) => return Self { list: Vec::new(), problem: Some(format!("edits.json cannot be read: {error}")) },
        };
        let Some(apps) = file.get("apps").and_then(Value::as_array) else {
            return Self { list: Vec::new(), problem: Some("edits.json has no \"apps\" list.".into()) };
        };
        let mut edits = Self::default();
        for (number, app) in apps.iter().enumerate() {
            let Some(app) = app.as_object() else {
                edits.problem = Some(format!("Edit {} is not an object.", number + 1));
                continue;
            };
            let text = |key: &str| app.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            let switch = |key: &str, default: bool| app.get(key).and_then(Value::as_bool).unwrap_or(default);
            let kind = match kind_of(app.get("type").unwrap_or(&Value::Null)) {
                Ok(kind) => kind,
                Err(why) => {
                    edits.problem = Some(format!("Edit {}: {why}.", number + 1));
                    continue;
                }
            };
            edits.list.push(Edit {
                app: text("app").trim().to_owned(),
                enabled: switch("enabled", true),
                kind,
                name: text("name"),
                fields: FIELDS.iter().map(|(key, _)| text(key)).collect(),
                stream: text("stream").trim().to_owned(),
                no_images: switch("no_images", false),
                no_time: switch("no_time", false),
            });
        }
        edits
    }

    /// The edits that can apply to something.
    pub fn active(&self) -> usize {
        self.list.iter().filter(|edit| edit.applies()).count()
    }

    /// Changes the activities the edits apply to; whether any changed.
    pub fn apply(&self, activities: &mut [Value]) -> bool {
        let mut changed = false;
        for activity in activities.iter_mut() {
            if kind(activity) == CUSTOM_STATUS {
                continue;
            }
            let original = activity.clone();
            for edit in self.list.iter().filter(|edit| edit.matches(&original)) {
                edit.apply(&original, activity);
            }
            changed |= *activity != original;
        }
        changed
    }
}

impl Edit {
    fn applies(&self) -> bool {
        self.enabled && !self.app.is_empty()
    }

    /// Whether this edit is for the activity: by its application ID, or by
    /// its name in any case.
    fn matches(&self, activity: &Value) -> bool {
        self.applies()
            && (activity.get("application_id").and_then(Value::as_str) == Some(self.app.as_str())
                || name(activity).eq_ignore_ascii_case(&self.app))
    }

    fn apply(&self, original: &Value, activity: &mut Value) {
        let Some(fields) = activity.as_object_mut() else { return };
        if let Some(kind) = self.kind {
            fields.insert("type".into(), kind.into());
        }
        if let Some(name) = filled(&self.name, original).filter(|name| !name.trim().is_empty()) {
            fields.insert("name".into(), name.into());
        }
        if self.kind == Some(STREAMING) && !self.stream.is_empty() {
            fields.insert("url".into(), self.stream.clone().into());
        }
        let mut assets = fields.get("assets").and_then(Value::as_object).cloned().unwrap_or_default();
        for ((key, in_assets), text) in FIELDS.iter().zip(&self.fields) {
            if text.is_empty() {
                continue;
            }
            let place: &mut Map<String, Value> = if *in_assets { &mut assets } else { &mut *fields };
            match filled(text, original).filter(|value| !value.trim().is_empty()) {
                Some(value) => place.insert((*key).into(), value.into()),
                None => place.remove(*key),
            };
        }
        if assets.is_empty() || self.no_images {
            fields.remove("assets");
        } else {
            fields.insert("assets".into(), Value::Object(assets));
        }
        if self.no_time {
            fields.remove("timestamps");
        }
    }
}

/// A field's text with the original's `:name:`, `:details:` and the rest
/// filled in, at most 128 characters; `None` for `null`, which takes the
/// field away.
fn filled(text: &str, original: &Value) -> Option<String> {
    if text.trim() == "null" {
        return None;
    }
    let top = |key: &str| original.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let asset = |key: &str| {
        original.get("assets").and_then(|assets| assets.get(key)).and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    let text = text
        .replace(":name:", &top("name"))
        .replace(":details:", &top("details"))
        .replace(":state:", &top("state"))
        .replace(":large_image:", &asset("large_image"))
        .replace(":large_text:", &asset("large_text"))
        .replace(":small_image:", &asset("small_image"))
        .replace(":small_text:", &asset("small_text"));
    Some(text.chars().take(128).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn edits(apps: Value) -> Edits {
        Edits::parse(&json!({ "apps": apps }).to_string())
    }

    #[test]
    fn the_starter_changes_nothing() {
        let starter = Edits::parse(STARTER);
        assert_eq!(starter.problem, None);
        assert_eq!(starter.active(), 0);
        let mut activities = vec![json!({"name": "Chess", "type": 0})];
        assert!(!starter.apply(&mut activities));
    }

    #[test]
    fn changes_the_type_and_text_of_the_application_named() {
        let edits = edits(json!([{
            "app": "1234567890",
            "type": "Listening",
            "name": "Music for :name:",
            "details": ":state:",
            "state": "null",
            "large_text": "Cover",
        }]));
        let mut activities = vec![
            json!({"name": "Chess", "type": 0, "application_id": "1234567890", "state": "Winning", "timestamps": {"start": 1}}),
            json!({"name": "Other", "type": 0, "application_id": "99"}),
        ];
        assert!(edits.apply(&mut activities));
        assert_eq!(
            activities[0],
            json!({"name": "Music for Chess", "type": 2, "application_id": "1234567890", "details": "Winning",
                   "assets": {"large_text": "Cover"}, "timestamps": {"start": 1}})
        );
        assert_eq!(activities[1], json!({"name": "Other", "type": 0, "application_id": "99"}));
    }

    #[test]
    fn matches_by_name_and_takes_away_images_and_time() {
        let edits = edits(json!([{ "app": "probe game", "type": "", "no_images": true, "no_time": true }]));
        let mut activities = vec![json!({"name": "Probe Game", "type": 0, "assets": {"large_image": "x"}, "timestamps": {"start": 1}})];
        assert!(edits.apply(&mut activities));
        assert_eq!(activities[0], json!({"name": "Probe Game", "type": 0}));
    }

    #[test]
    fn streams_only_as_streaming_and_leaves_custom_status() {
        let edits = edits(json!([
            { "app": "Game", "type": "Streaming", "stream": "https://www.twitch.tv/someone" },
            { "app": "Custom Status", "type": "Playing", "name": "x" },
        ]));
        let mut activities = vec![json!({"name": "Game", "type": 0}), json!({"name": "Custom Status", "type": 4, "state": "hi"})];
        assert!(edits.apply(&mut activities));
        assert_eq!(activities[0], json!({"name": "Game", "type": 1, "url": "https://www.twitch.tv/someone"}));
        assert_eq!(activities[1], json!({"name": "Custom Status", "type": 4, "state": "hi"}));
    }

    #[test]
    fn mistakes_are_said() {
        assert!(Edits::parse("{").problem.is_some());
        assert!(Edits::parse("{}").problem.is_some());
        let bad = edits(json!([{ "app": "x", "type": "Sleeping" }, { "app": "y", "enabled": false }, 5]));
        assert!(bad.problem.is_some());
        assert_eq!(bad.list.len(), 1);
        assert_eq!(bad.active(), 0);
        assert_eq!(edits(json!([{ "app": "x", "type": 4 }])).list.len(), 0);
    }
}
