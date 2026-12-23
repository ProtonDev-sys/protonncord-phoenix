//! The activity the page describes, as Discord takes it.

use protonncord_plugin_kit::presence::{STREAMING, kind_named, link, picture, stream_link};
use serde_json::{Map, Value, json};

/// The longest line of text Discord shows of an activity, and the longest
/// label of a button.
const LINE: usize = 128;
const LABEL: usize = 32;
/// The most buttons Discord shows.
const BUTTONS: usize = 2;

/// What the options make: the activity to add, and what of it is missing.
#[derive(Debug, Default, PartialEq)]
pub struct Made {
    pub activity: Option<Value>,
    pub problem: Option<&'static str>,
}

fn cut(text: &str, most: usize) -> String {
    text.trim().chars().take(most).collect()
}

/// A button's label and link from `Label https://link`, as they were typed
/// before the page had a table for them.
pub fn button_of(option: &str) -> Option<[String; 2]> {
    let (label, link) = option.trim().rsplit_once(char::is_whitespace)?;
    Some([label.trim().to_owned(), link.to_owned()])
}

/// The activity the options describe, `since` when its time counts, in
/// milliseconds since 1970.
pub fn make(text: impl Fn(&str) -> String, buttons: &[Vec<String>], since: Option<u64>, pictures: bool) -> Made {
    let name = cut(&text("name"), LINE);
    if name.is_empty() {
        return Made { activity: None, problem: Some("Give the activity a name.") };
    }
    let kind = kind_named(&text("type")).unwrap_or_default();
    let mut activity = Map::new();
    activity.insert("name".into(), json!(name));
    activity.insert("type".into(), json!(kind));
    let mut problem = None;
    for key in ["details", "state"] {
        let line = cut(&text(key), LINE);
        if !line.is_empty() {
            activity.insert(key.into(), json!(line));
        }
    }
    if kind == STREAMING {
        match stream_link(&text("stream")) {
            Some(link) => {
                activity.insert("url".into(), json!(link));
            }
            None => problem = Some("Streaming needs the link of a Twitch channel or a YouTube video."),
        }
    }
    if let Some(since) = since {
        activity.insert("timestamps".into(), json!({ "start": since }));
    }
    if pictures {
        let app = text("app");
        let app = app.trim();
        if app.len() >= 17 && app.bytes().all(|byte| byte.is_ascii_digit()) {
            activity.insert("application_id".into(), json!(app));
        } else if !app.is_empty() {
            problem = Some("An application's ID is a number of 17 or more digits.");
        }
        let mut assets = Map::new();
        for key in ["large", "small"] {
            let picture = picture(&text(key));
            if picture.is_empty() {
                continue;
            }
            if picture.starts_with("https://") || picture.starts_with("http://") {
                problem = Some("A picture has to be on Discord: send it somewhere, then copy its link.");
                continue;
            }
            if !picture.starts_with("mp:") && !activity.contains_key("application_id") {
                problem = Some("A picture that is not a link needs the ID of its application.");
                continue;
            }
            assets.insert(format!("{key}_image"), json!(picture));
            let words = cut(&text(&format!("{key}_text")), LINE);
            if !words.is_empty() {
                assets.insert(format!("{key}_text"), json!(words));
            }
        }
        if !assets.is_empty() {
            activity.insert("assets".into(), Value::Object(assets));
        }
    }
    let mut labels = Vec::new();
    let mut links = Vec::new();
    for button in buttons {
        let (label, link) = (cut(&button[0], LABEL), link(&button[1]));
        match link {
            Some(link) if !label.is_empty() => {
                labels.push(label);
                links.push(link);
            }
            _ => problem = Some("A button needs a label and a link."),
        }
    }
    if labels.len() > BUTTONS {
        labels.truncate(BUTTONS);
        links.truncate(BUTTONS);
        problem = Some("Discord shows two buttons at most.");
    }
    if !labels.is_empty() {
        activity.insert("buttons".into(), json!(labels));
        activity.insert("metadata".into(), json!({ "button_urls": links }));
    }
    Made { activity: Some(Value::Object(activity)), problem }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> String {
        move |id| pairs.iter().find(|(key, _)| *key == id).map(|(_, value)| value.to_string()).unwrap_or_default()
    }

    fn buttons(rows: &[[&str; 2]]) -> Vec<Vec<String>> {
        rows.iter().map(|cells| cells.iter().map(|cell| cell.to_string()).collect()).collect()
    }

    #[test]
    fn a_name_alone_is_an_activity() {
        let made = make(options(&[("name", "Chess"), ("type", "Playing")]), &[], None, false);
        assert_eq!(made, Made { activity: Some(json!({"name": "Chess", "type": 0})), problem: None });
        assert_eq!(make(options(&[("name", " ")]), &[], None, false).activity, None);
    }

    #[test]
    fn lines_time_pictures_and_buttons_are_added() {
        let made = make(
            options(&[
                ("name", "Music"),
                ("type", "Listening"),
                ("details", " A song "),
                ("large", "https://cdn.discordapp.com/attachments/1/2/cover.png?ex=1"),
                ("large_text", "The cover"),
                ("small", "note"),
                ("app", "12345678901234567"),
            ]),
            &buttons(&[["Listen here", "example.org/a"], ["Site", "http://example.org"]]),
            Some(1000),
            true,
        );
        let activity = made.activity.unwrap();
        assert_eq!(activity["type"], 2);
        assert_eq!(activity["details"], "A song");
        assert_eq!(activity["timestamps"]["start"], 1000);
        assert_eq!(activity["application_id"], "12345678901234567");
        assert_eq!(
            activity["assets"],
            json!({"large_image": "mp:attachments/1/2/cover.png?ex=1", "large_text": "The cover", "small_image": "note"})
        );
        assert_eq!(activity["buttons"], json!(["Listen here", "Site"]));
        assert_eq!(activity["metadata"]["button_urls"], json!(["https://example.org/a", "http://example.org"]));
        assert_eq!(made.problem, None);
    }

    #[test]
    fn mistakes_are_said_and_left_out() {
        let made = |pairs, rows: &[[&str; 2]], pictures| {
            let made = make(options(pairs), &buttons(rows), None, pictures);
            (made.activity.unwrap(), made.problem.is_some())
        };
        let (activity, said) = made(&[("name", "x")], &[["Label", "no link"], ["", "https://a.b"]], false);
        assert!(activity.get("buttons").is_none() && said);
        let (activity, said) = made(&[("name", "x")], &[["1", "a.b"], ["2", "a.b"], ["3", "a.b"]], false);
        assert!(activity["buttons"] == json!(["1", "2"]) && said);
        let (activity, said) = made(&[("name", "x"), ("type", "Streaming"), ("stream", "https://evil.example")], &[], false);
        assert!(activity.get("url").is_none() && said);
        let (activity, said) = made(&[("name", "x"), ("large", "cover"), ("app", "nope")], &[], true);
        assert!(activity.get("assets").is_none() && activity.get("application_id").is_none() && said);
        let (activity, said) = made(&[("name", "x"), ("large", "https://example.org/a.png")], &[], true);
        assert!(activity.get("assets").is_none() && said);
        // What the page hides is not sent.
        assert_eq!(made(&[("name", "x"), ("large", "cover")], &[], false), (json!({"name": "x", "type": 0}), false));
    }

    #[test]
    fn an_old_button_is_its_label_and_link() {
        assert_eq!(button_of(" Listen here https://a.b ").unwrap(), ["Listen here", "https://a.b"]);
        assert_eq!(button_of("alone"), None);
    }
}
