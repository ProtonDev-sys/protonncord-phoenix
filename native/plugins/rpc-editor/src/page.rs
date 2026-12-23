//! The page: a row for each activity, folding open on what it is shown as.

use crate::edits::{Edit, FIELDS, own};
use protoncord_phoenix_api::options::Row;
use protonncord_plugin_kit::{
    known::{Known, List, Setting},
    one_line,
    presence::{self, STREAMING},
};
use serde_json::Value;
use std::collections::HashMap;

/// The types an activity can be shown as, as Discord numbers them.
const KINDS: [(u64, &str); 5] = [(0, "Playing"), (1, "Streaming"), (2, "Listening"), (3, "Watching"), (5, "Competing")];
/// The most rows published; a page holds 256.
const MOST: usize = 250;

/// The IDs of an activity's rows, after its own; `FIELDS`' are theirs.
const KIND: &str = "type";
const NAME: &str = "name";
const STREAM: &str = "stream";
const LINES: &str = "lines";
const TIME: &str = "time";
const IMAGES: &str = "images";
const RESET: &str = "reset";

/// The row of an activity an event is for, and which under it, if any.
pub fn row_of(id: &str) -> Option<(&str, Option<&str>)> {
    let key = id.strip_prefix("activity.")?;
    Some(match key.split_once('.') {
        Some((_, part)) => (&id[..id.len() - part.len() - 1], Some(part)),
        None => (id, None),
    })
}

/// All the rows, given each activity as it last came from Discord.
pub fn rows(list: &List<Edit>, originals: &HashMap<String, Value>) -> Vec<Row> {
    let mut rows = Vec::new();
    for known in list.shown() {
        let original = originals.get(&known.row()).unwrap_or(&Value::Null);
        let head = Row::Switch { id: known.row(), title: known.name.clone(), subtitle: String::new(), checked: known.setting.on }
            .tagged(if list.runs(known) { "Now" } else { "" });
        let under = under(known, original);
        if rows.len() + 1 + under.len() > MOST {
            break;
        }
        rows.push(head);
        rows.extend(under.into_iter().map(Row::under));
    }
    if rows.is_empty() {
        rows.push(Row::Text { title: "What you play or listen to shows here".into(), subtitle: String::new() });
    }
    rows
}

fn under(known: &Known<Edit>, original: &Value) -> Vec<Row> {
    let (edit, row) = (&known.setting, known.row());
    let id = |part: &str| format!("{row}.{part}");
    let kind = edit.kind.or(known.kind);
    let field = |part: &str, title: &str, value: &str, hint: &str| Row::Field {
        id: id(part),
        title: title.into(),
        subtitle: String::new(),
        value: value.into(),
        hint: if hint.is_empty() { String::new() } else { one_line(hint, 48) },
        search: false,
    };
    let switch = |part: &str, title: &str, checked: bool| Row::Switch { id: id(part), title: title.into(), subtitle: String::new(), checked };
    // A field that is empty shows what the activity's own text is.
    let text = |at: usize, title: &str, without: &str| {
        let own = own(original, FIELDS[at]);
        field(FIELDS[at].0, title, &edit.fields[at], if own.is_empty() { without } else { own })
    };
    let has = |at: usize| !edit.fields[at].is_empty() || !own(original, FIELDS[at]).is_empty();

    let mut rows = vec![Row::Choice {
        id: id(KIND),
        title: "Show as".into(),
        subtitle: String::new(),
        options: KINDS.iter().map(|(_, name)| (*name).to_owned()).collect(),
        chosen: KINDS.iter().position(|(number, _)| Some(*number) == kind).unwrap_or(0),
    }];
    if kind == Some(STREAMING) {
        rows.push(field(STREAM, "Stream link", &edit.stream, "twitch.tv/\u{2026} or youtube.com/\u{2026}"));
    }
    rows.push(field(NAME, "Name", &edit.name, &known.name));
    if edit.no_lines {
        rows.push(field(FIELDS[0].0, "First line", &edit.fields[0], "None"));
        rows.push(field(FIELDS[1].0, "Second line", &edit.fields[1], "None"));
    } else {
        rows.push(text(0, "First line", "Its own"));
        rows.push(text(1, "Second line", "Its own"));
    }
    rows.push(switch(LINES, "Its own lines", !edit.no_lines));
    rows.push(switch(TIME, "Time", !edit.no_time));
    rows.push(switch(IMAGES, "Pictures", !edit.no_images));
    if !edit.no_images {
        const LINK: &str = "Link to a picture on Discord";
        // The own picture's name says nothing to a person.
        rows.push(field(FIELDS[2].0, "Large picture", &edit.fields[2], LINK));
        if has(2) {
            rows.push(text(3, "Its text", "None"));
            rows.push(field(FIELDS[4].0, "Small picture", &edit.fields[4], LINK));
        }
        if has(4) {
            rows.push(text(5, "Its text", "None"));
        }
    }
    if edit.is_set() {
        rows.push(Row::Button { id: id(RESET), title: "Show it as it is".into(), subtitle: String::new(), label: "Reset".into() });
    }
    rows
}

/// Changes an activity's edit by one of its rows: `part` under it, or its
/// own switch. `typed` reads a field. Returns whether there is such a row.
pub fn change(known: &mut Known<Edit>, part: Option<&str>, value: u8, typed: impl FnOnce() -> Option<String>) -> bool {
    let edit = &mut known.setting;
    let Some(part) = part else {
        edit.on = value != 0;
        return true;
    };
    match part {
        KIND => {
            let Some(&(kind, _)) = KINDS.get(usize::from(value)) else { return false };
            edit.kind = (known.kind != Some(kind)).then_some(kind);
        }
        LINES => edit.no_lines = value == 0,
        TIME => edit.no_time = value == 0,
        IMAGES => edit.no_images = value == 0,
        RESET => {
            *edit = Edit::default();
            return true;
        }
        _ => {
            let place = match part {
                NAME => &mut edit.name,
                STREAM => &mut edit.stream,
                _ => match FIELDS.iter().position(|(key, _)| *key == part) {
                    Some(at) => &mut edit.fields[at],
                    None => return false,
                },
            };
            let Some(typed) = typed() else { return false };
            *place = typed.trim().chars().take(512).collect();
        }
    }
    // What is set shows at once, and an activity back as it was has no edit.
    edit.on = *edit != (Edit { on: edit.on, ..Edit::default() });
    true
}

/// What to tell the user of an edit that Discord does not show whole.
pub fn problem(known: &Known<Edit>) -> &'static str {
    let edit = &known.setting;
    if edit.on && edit.kind == Some(STREAMING) && presence::stream_link(&edit.stream).is_none() {
        "Streaming needs the link of a Twitch channel or a YouTube video."
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list() -> (List<Edit>, HashMap<String, Value>) {
        let chess = json!({"name": "Chess", "type": 0, "details": "Winning", "assets": {"large_image": "1", "large_text": "Board"}});
        let mut list = List::new(8);
        list.meet(std::slice::from_ref(&chess));
        let originals = HashMap::from([(list.known[0].row(), chess)]);
        (list, originals)
    }

    /// Each row under the first: its ID's end, title, and what it holds or
    /// says while empty.
    fn shown(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Under(row) => Some(&**row),
                _ => None,
            })
            .map(|row| match row {
                Row::Field { title, value, hint, .. } if value.is_empty() => format!("{title}: ({hint})"),
                Row::Field { title, value, .. } => format!("{title}: {value}"),
                Row::Switch { title, checked, .. } => format!("{title}: {checked}"),
                Row::Choice { title, options, chosen, .. } => format!("{title}: {}", options[*chosen]),
                Row::Button { title, .. } => title.clone(),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn a_row_folds_open_on_the_activitys_own_text() {
        let (list, originals) = list();
        let rows = rows(&list, &originals);
        let Row::Tagged(tag, head) = &rows[0] else { panic!("not tagged") };
        assert_eq!(tag, "Now");
        assert!(matches!(&**head, Row::Switch { title, checked: false, .. } if title == "Chess"));
        assert_eq!(
            shown(&rows),
            [
                "Show as: Playing",
                "Name: (Chess)",
                "First line: (Winning)",
                "Second line: (Its own)",
                "Its own lines: true",
                "Time: true",
                "Pictures: true",
                "Large picture: (Link to a picture on Discord)",
                "Its text: (Board)",
                "Small picture: (Link to a picture on Discord)",
            ]
        );
        assert_eq!(super::rows(&List::new(8), &HashMap::new()).len(), 1, "a line that says so while there are none");
    }

    #[test]
    fn rows_change_the_edit_and_put_it_on() {
        let (mut list, originals) = list();
        let row = list.known[0].row();
        let name = format!("{row}.name");
        assert_eq!(row_of(&name), Some((row.as_str(), Some("name"))));
        assert_eq!(row_of(&row), Some((row.as_str(), None)));
        assert_eq!(row_of("other"), None);
        let known = list.of_row(&row).unwrap();
        assert!(change(known, Some("name"), 0, || Some(" Tetris ".into())));
        assert!(known.setting.on && known.setting.name == "Tetris");
        assert!(change(known, Some("type"), 1, || None));
        assert_eq!(known.setting.kind, Some(STREAMING));
        assert_ne!(problem(known), "");
        assert!(change(known, Some("stream"), 0, || Some("twitch.tv/x".into())));
        assert_eq!(problem(known), "");
        assert!(change(known, Some("lines"), 0, || None) && known.setting.no_lines);
        assert!(change(known, Some("images"), 0, || None) && known.setting.no_images);
        assert!(change(known, None, 0, || None) && !known.setting.on, "off, with what was set kept");
        assert!(!change(known, Some("nothing"), 0, || None));
        assert_eq!(
            shown(&rows(&list, &originals)),
            [
                "Show as: Streaming",
                "Stream link: twitch.tv/x",
                "Name: Tetris",
                "First line: (None)",
                "Second line: (None)",
                "Its own lines: false",
                "Time: true",
                "Pictures: false",
                "Show it as it is",
            ]
        );
        assert!(change(list.of_row(&row).unwrap(), Some("reset"), 0, || None));
        assert!(!list.known[0].setting.is_set());
        // Its own type again is no edit.
        assert!(change(list.of_row(&row).unwrap(), Some("type"), 0, || None));
        assert!(!list.known[0].setting.is_set());
    }

    #[test]
    fn a_long_list_fits_the_page() {
        let mut list = List::new(8);
        for at in 0..60 {
            list.set(&format!("Game {at}"), Edit { on: true, ..Edit::default() });
        }
        assert!(rows(&list, &HashMap::new()).len() <= MOST);
    }
}
