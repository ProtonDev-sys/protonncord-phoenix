//! A value for each of some people, such as a colour or a time zone, set on
//! the plugin's page: a list they are picked for by name, and a row of its
//! own for each, titled with their name.
//!
//! It is kept as one text beside the plugin's options, `who=value` parted by
//! commas. `who` is a user's ID or, from when these were typed in one field,
//! a username or a name shown. Whoever is met under that username is kept by
//! their ID from then on.

use crate::{
    header::{Headed, author_id, headed},
    saved,
};
use protoncord_phoenix_api::{
    Host, PEOPLE, Settings, Shape,
    options::{Row, ids_in},
};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The row people are picked in.
const LIST: &str = "people";
/// The most people: a field holds 4,000 bytes, which is 190 IDs.
const MOST: usize = 190;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Who {
    Person(u64),
    Named(String),
}

impl Who {
    fn read(text: &str) -> Self {
        let id = text.len() >= 15 && text.bytes().all(|byte| byte.is_ascii_digit());
        text.parse().ok().filter(|_| id).map_or_else(|| Self::Named(text.to_owned()), Self::Person)
    }

    fn written(&self) -> String {
        match self {
            Self::Person(id) => id.to_string(),
            Self::Named(name) => name.clone(),
        }
    }

    /// The ID of their row, which may only be plain letters.
    fn row(&self) -> String {
        match self {
            Self::Person(id) => format!("who.{id}"),
            Self::Named(name) => format!("name.{}", name.bytes().take(28).map(|byte| format!("{byte:02x}")).collect::<String>()),
        }
    }

    /// The title of their row: the host writes a person's name there.
    fn title(&self) -> String {
        match self {
            Self::Person(id) => format!("<@{id}>"),
            Self::Named(name) => name.clone(),
        }
    }
}

type Pairs = Vec<(Who, String)>;

/// `text` as it is kept. With `bare`, a person may have no value yet.
fn read(text: &str, bare: bool) -> Pairs {
    let mut pairs: Pairs = Vec::new();
    for (who, value) in text.split([',', ';', '\n']).filter_map(|pair| pair.split_once('=')) {
        let (who, value) = (Who::read(who.trim()), value.trim());
        let named = matches!(&who, Who::Named(_));
        let fits = who != Who::Named(String::new()) && (!value.is_empty() || (bare && !named));
        // The first of two for the same person is the one that counts.
        if fits && pairs.len() < MOST && !pairs.iter().any(|(own, _)| *own == who) {
            pairs.push((who, value.to_owned()));
        }
    }
    pairs
}

fn written(pairs: &Pairs) -> String {
    pairs.iter().map(|(who, value)| format!("{}={value}", who.written())).collect::<Vec<_>>().join(", ")
}

/// `pairs` for the people `ids` and nobody else picked, each new one with
/// `first` for a value. Those kept by name have no ID to be picked by, and
/// stay.
fn picked(pairs: &mut Pairs, ids: &[u64], first: impl Fn(u64) -> String) {
    pairs.retain(|(who, _)| match who {
        Who::Person(id) => ids.contains(id),
        Who::Named(_) => true,
    });
    for &id in ids {
        if pairs.len() < MOST && !pairs.iter().any(|(who, _)| *who == Who::Person(id)) {
            pairs.push((Who::Person(id), first(id)));
        }
    }
}

/// Which of `pairs` the author of `line` is: by ID first, then by username,
/// then by the name shown.
fn author_of(pairs: &Pairs, line: &Headed) -> Option<usize> {
    let author = &line.message.author;
    let named = |name: &str| pairs.iter().position(|(who, _)| matches!(who, Who::Named(own) if !name.is_empty() && own.eq_ignore_ascii_case(name)));
    pairs
        .iter()
        .position(|(who, _)| *who == Who::Person(author.id))
        .or_else(|| named(&author.username))
        .or_else(|| named(&line.name))
}

/// The author of a line, when they have a value.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub line: Headed,
    pub value: String,
    /// They were kept by name and are now by ID: the page is to be shown
    /// again.
    pub met: bool,
}

fn find(pairs: &mut Pairs, json: &str) -> Option<Found> {
    // Nearly every line is by somebody else, which their ID alone tells.
    if pairs.iter().all(|(who, _)| matches!(who, Who::Person(_)))
        && let Some(author) = author_id(json)
        && !pairs.iter().any(|(who, _)| *who == Who::Person(author))
    {
        return None;
    }
    let line = headed(json)?;
    let at = author_of(pairs, &line)?;
    let value = pairs[at].1.clone();
    let author = &line.message.author;
    let met = author.id != 0
        && line.webhook == 0
        && matches!(&pairs[at].0, Who::Named(name) if name.eq_ignore_ascii_case(&author.username));
    if met {
        pairs[at].0 = Who::Person(author.id);
    }
    Some(Found { line, value, met })
}

pub struct People {
    host: Host,
    /// What the text is saved under.
    key: &'static str,
    /// Whether somebody may be picked and have no value yet. Otherwise a
    /// row that is emptied takes its person off.
    bare: bool,
    pairs: Mutex<Pairs>,
}

impl People {
    pub fn load(host: Host, key: &'static str, bare: bool) -> Self {
        let pairs = read(&saved::text(host, key).unwrap_or_default(), bare);
        Self { host, key, bare, pairs: Mutex::new(pairs) }
    }

    fn lock(&self) -> MutexGuard<'_, Pairs> {
        self.pairs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The author of the line a header decorator was given, if they have a
    /// value.
    pub fn of(&self, json: &str) -> Option<Found> {
        let mut pairs = self.lock();
        if pairs.is_empty() {
            return None;
        }
        let found = find(&mut pairs, json)?;
        let text = found.met.then(|| written(&pairs));
        drop(pairs);
        if let Some(text) = text {
            let _ = saved::write(self.host, self.key, &text);
        }
        Some(found)
    }

    /// The rows of the page: the list people are picked in, with `menu` as
    /// the item in a person's own menu, and what `row` makes of each one's
    /// row ID, title and value.
    pub fn rows(&self, menu: &'static str, row: impl Fn(String, String, &str) -> Row) -> Vec<Row> {
        let pairs = self.lock();
        let ids: Vec<String> = pairs.iter().filter(|(who, _)| matches!(who, Who::Person(_))).map(|(who, _)| who.written()).collect();
        let list = Row::Shaped {
            id: LIST.into(),
            title: "People".into(),
            subtitle: String::new(),
            value: ids.join(", "),
            hint: String::new(),
            shape: Shape::List { of: PEOPLE, menu },
        };
        std::iter::once(list).chain(pairs.iter().map(|(who, value)| row(who.row(), who.title(), value))).collect()
    }

    /// Takes what the row `id` was set to and saves it: who is picked, each
    /// new one with `first` for a value, or one's value, which is `value` or
    /// `None` for what is none. Whether anything changed; `None` for a row
    /// that is not one of these.
    pub fn set(
        &self,
        settings: Settings,
        id: &str,
        first: impl Fn(u64) -> String,
        value: impl FnOnce() -> Option<String>,
    ) -> Option<bool> {
        let list = if id == LIST { Some(settings.input_text(LIST, 0).ok()?) } else { None };
        if list.is_none() && !id.starts_with("who.") && !id.starts_with("name.") {
            return None;
        }
        let value = if list.is_none() { value() } else { None };
        let mut pairs = self.lock();
        let before = pairs.clone();
        match (list, value) {
            (Some(text), _) => picked(&mut pairs, &ids_in(&text), first),
            (None, Some(value)) => {
                if let Some(at) = pairs.iter().position(|(who, _)| who.row() == id) {
                    let keep = !value.is_empty() || (self.bare && matches!(pairs[at].0, Who::Person(_)));
                    if keep { pairs[at].1 = value } else { drop(pairs.remove(at)) }
                }
            }
            (None, None) => {}
        }
        let text = (*pairs != before).then(|| written(&pairs));
        drop(pairs);
        Some(text.is_some_and(|text| saved::write(self.host, self.key, &text).is_ok()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANN: u64 = 123_456_789_012_345_678;
    const BOB: u64 = 223_456_789_012_345_678;

    fn line(id: u64, username: &str, name: &str) -> String {
        serde_json::json!({
            "id": "1", "channel_id": "2", "guild_id": null, "content": "hi \"author\":{\"id\":\"5\"", "name": name,
            "author": {"id": id.to_string(), "username": username, "global_name": name, "bot": false},
        })
        .to_string()
    }

    #[test]
    fn what_is_kept_is_read_back() {
        let pairs = read(&format!("{ANN}=#ff0000, someone = #00ff00;{ANN}=#0000ff\nnobody=, {BOB}="), false);
        assert_eq!(pairs, [(Who::Person(ANN), "#ff0000".to_owned()), (Who::Named("someone".into()), "#00ff00".into())]);
        assert_eq!(read(&written(&pairs), false), pairs);
        // Somebody with no value yet is kept where that may be.
        assert_eq!(read(&format!("{BOB}=, nobody="), true), [(Who::Person(BOB), String::new())]);
        assert!(read("", true).is_empty());
    }

    #[test]
    fn picking_adds_and_takes_off() {
        let mut pairs = read(&format!("{ANN}=red, someone=blue"), false);
        picked(&mut pairs, &[ANN, BOB], |_| "green".into());
        assert_eq!(written(&pairs), format!("{ANN}=red, someone=blue, {BOB}=green"));
        picked(&mut pairs, &[BOB], |_| "red".into());
        assert_eq!(written(&pairs), format!("someone=blue, {BOB}=green"));
        picked(&mut pairs, &(1..=500).map(|id| ANN + id).collect::<Vec<_>>(), |_| "red".into());
        assert_eq!(pairs.len(), MOST);
    }

    #[test]
    fn an_author_is_found_by_id_then_by_name() {
        let mut pairs = read(&format!("{ANN}=red"), false);
        assert_eq!(find(&mut pairs, &line(BOB, "someone", "Some One")), None);
        assert_eq!(find(&mut pairs, &line(ANN, "someone", "Some One")).map(|found| (found.value, found.met)), Some(("red".into(), false)));
        let mut pairs = read(&format!("Some One=blue, {ANN}=red, someone=green"), false);
        assert_eq!(find(&mut pairs, &line(ANN, "someone", "Some One")).unwrap().value, "red");
        // A shown name may be anybody's, so it stays a name.
        assert_eq!(find(&mut pairs, &line(BOB, "other", "some one")).map(|found| (found.value, found.met)), Some(("blue".into(), false)));
        // A username is one person's.
        assert_eq!(find(&mut pairs, &line(BOB, "someone", "x")).map(|found| (found.value, found.met)), Some(("green".into(), true)));
        assert_eq!(written(&pairs), format!("Some One=blue, {ANN}=red, {BOB}=green"));
    }

    #[test]
    fn rows_have_ids_the_host_takes() {
        assert_eq!(Who::Person(ANN).row(), format!("who.{ANN}"));
        let long = Who::Named("ø a very long name shown that somebody once typed here".into());
        assert!(long.row().len() <= 64 && long.row().bytes().all(|byte| byte.is_ascii_graphic()));
        assert_eq!(Who::Person(ANN).title(), format!("<@{ANN}>"));
        assert_eq!(Who::read("123"), Who::Named("123".into()));
    }
}
