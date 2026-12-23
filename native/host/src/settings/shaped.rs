//! Fields of a plugin's page that are set by hand, not typed: a slider, a
//! colour, and people, conversations or servers picked by name.
//!
//! To the plugin each is a text field like any other: its text is a number,
//! a colour or IDs, and the plugin is told when it changed. How the host
//! draws it is the field's [`Shape`]. A list may also name an item for the
//! menu of what it lists, which puts what the menu was opened on in the
//! list or takes it out: right-clicking somebody is how a person is picked.
//!
//! A table's cells are text fields of their own beside the one that holds
//! it all: leaving one that was changed writes its row into the table's
//! text, which is what the plugin reads. The row after the last is empty,
//! and typing in it adds one.

use super::{PageItem, commit_input, field, input_key, input_of};
use crate::events;
use crate::menus;
use protoncord_phoenix_api::{CELL_END, MAX_COLUMNS, MENU_CHANNEL, MENU_GUILD, MENU_USER, ROW_END};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// How a text field is set.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) enum Shape {
    /// By typing in it.
    #[default]
    Line,
    /// By dragging: a number from `low` to `high` in steps of `step`, shown
    /// with `unit` after it.
    Slider { low: f32, high: f32, step: f32, unit: String },
    /// With a colour picker: `#rrggbb`, or nothing where it is `optional`.
    Colour { optional: bool },
    /// From the fonts Windows has: a family's name, or nothing.
    Font,
    /// By name: the IDs of who or what is picked.
    Who(Who),
    /// A row at a time: rows parted by `ROW_END`, of a cell for each of
    /// these columns parted by `CELL_END`. What a column is called shows in
    /// its cells while they are empty.
    Table(Vec<String>),
}

// A slider's numbers are finite, as `parse` checks.
impl Eq for Shape {}

/// What a list may hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Who {
    pub(crate) people: bool,
    /// Of people, those the account blocked or ignored.
    pub(crate) blocked: bool,
    /// DMs and group DMs.
    pub(crate) chats: bool,
    /// The channels of servers.
    pub(crate) channels: bool,
    pub(crate) servers: bool,
}

impl Shape {
    /// The shape `text` names: `slider <low> <high> <step> [unit]`,
    /// `colour`, `colour optional`, `font`, `table` and its columns, or any of
    /// `people`, `blocked`, `chats`, `channels` and `servers`. Nothing is a
    /// line typed in.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut words = text.split_whitespace();
        let Some(kind) = words.next() else { return Some(Self::Line) };
        match kind {
            "slider" => {
                let mut number = || words.next()?.parse::<f32>().ok().filter(|number| number.is_finite());
                let (low, high, step) = (number()?, number()?, number()?);
                let unit = words.next().unwrap_or_default().to_owned();
                let fits = low < high && step > 0.0 && step <= high - low && unit.chars().count() <= 8 && words.next().is_none();
                fits.then_some(Self::Slider { low, high, step, unit })
            }
            "colour" => match (words.next(), words.next()) {
                (None, _) => Some(Self::Colour { optional: false }),
                (Some("optional"), None) => Some(Self::Colour { optional: true }),
                _ => None,
            },
            "font" => words.next().is_none().then_some(Self::Font),
            "table" => {
                let columns: Vec<String> = text.trim_start()["table".len()..].split('|').map(|column| column.trim().to_owned()).collect();
                let fit = |column: &String| (1..=60).contains(&column.chars().count());
                ((1..=MAX_COLUMNS).contains(&columns.len()) && columns.iter().all(fit)).then_some(Self::Table(columns))
            }
            _ => {
                let mut who = Who::default();
                for word in std::iter::once(kind).chain(words) {
                    let named = match word {
                        "people" => &mut who.people,
                        "blocked" => &mut who.blocked,
                        "chats" => &mut who.chats,
                        "channels" => &mut who.channels,
                        "servers" => &mut who.servers,
                        _ => return None,
                    };
                    *named = true;
                }
                Some(Self::Who(who))
            }
        }
    }

    pub(crate) fn is_line(&self) -> bool {
        *self == Self::Line
    }
}

impl TryFrom<String> for Shape {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text).ok_or_else(|| format!("{text:?} is not a shape a field can have"))
    }
}

impl From<Shape> for String {
    fn from(shape: Shape) -> Self {
        match shape {
            Shape::Line => Self::new(),
            Shape::Slider { low, high, step, unit } => format!("slider {low} {high} {step} {unit}").trim_end().to_owned(),
            Shape::Colour { optional } => if optional { "colour optional" } else { "colour" }.to_owned(),
            Shape::Font => "font".to_owned(),
            Shape::Who(who) => {
                let words = [
                    (who.people, "people"),
                    (who.blocked, "blocked"),
                    (who.chats, "chats"),
                    (who.channels, "channels"),
                    (who.servers, "servers"),
                ];
                words.iter().filter(|(on, _)| *on).map(|(_, word)| *word).collect::<Vec<_>>().join(" ")
            }
            Shape::Table(columns) => format!("table {}", columns.join("|")),
        }
    }
}

/// The shape of the field `key`, on a plugin's page or in its menu.
fn shape_of(key: &str) -> Option<Shape> {
    let (plugin, channel, id) = input_of(key)?;
    let own = |items: &[PageItem]| {
        items.iter().find_map(|item| match item {
            PageItem::Input { id: own, look, .. } if own == id => Some(look.shape.clone()),
            _ => None,
        })
    };
    if channel == 0 {
        own(&super::shown_page(plugin)?.0.items)
    } else {
        super::COMPOSER_MENUS.read().unwrap_or_else(PoisonError::into_inner).get(&(plugin.to_owned(), channel)).and_then(|menu| own(&menu.items))
    }
}

/// What fields held before the host set them, and when: a plugin that is
/// still answering an earlier change publishes the text from before the
/// latest, which must not come back.
static BEFORE: Mutex<Vec<(String, String, Instant)>> = Mutex::new(Vec::new());

/// How long a plugin may take to answer a change.
const ANSWERS: Duration = Duration::from_secs(3);

/// Whether `text`, which a plugin publishes for its field `key`, is what
/// the field held before what the user has since set by hand.
pub(super) fn is_past(key: &str, text: &str) -> bool {
    let mut before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
    before.retain(|(.., at)| at.elapsed() < ANSWERS);
    before.iter().any(|(own, past, _)| own == key && past == text)
}

/// What plugins published for a field while [`is_past`] held it back, and
/// when.
static HELD: Mutex<Vec<(String, String, Instant)>> = Mutex::new(Vec::new());

/// Keeps `text`, which `key`'s plugin published and [`is_past`] holds back.
/// Where the plugin says nothing newer it was its answer, a change it did
/// not take, and the field goes back to it.
pub(super) fn hold(key: &str, text: &str) {
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let waiting = held.iter().any(|(own, ..)| own == key);
    held.retain(|(own, ..)| own != key);
    held.push((key.to_owned(), text.to_owned(), Instant::now()));
    drop(held);
    if waiting {
        return;
    }
    let key = key.to_owned();
    let settle = move || {
        let mut wait = ANSWERS;
        loop {
            std::thread::sleep(wait);
            let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(at) = held.iter().position(|(own, ..)| *own == key) else { return };
            wait = ANSWERS.saturating_sub(held[at].2.elapsed());
            if wait.is_zero() {
                let (_, text, _) = held.remove(at);
                drop(held);
                field::set_text(&key, &text);
                if let Some(Shape::Table(columns)) = shape_of(&key) {
                    fill(&key, &text, columns.len());
                }
                super::native::redraw_soon();
                return;
            }
        }
    };
    let _ = std::thread::Builder::new().name("protoncord-field".into()).stack_size(128 * 1024).spawn(settle);
}

/// The field `key` has something newer than what [`hold`] keeps for it.
pub(super) fn let_go(key: &str) {
    HELD.lock().unwrap_or_else(PoisonError::into_inner).retain(|(own, ..)| own != key);
}

/// Has the plugin read `text` from its field `key`.
fn give(key: &str, text: &str) {
    let_go(key);
    let was = field::text(key);
    if was != text {
        let mut before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
        // What it holds now is not past, if it has been that already.
        before.retain(|(own, past, _)| own != key || past != text);
        before.push((key.to_owned(), was, Instant::now()));
    }
    field::set_text(key, text);
    commit_input(key, text);
    crate::palette::refresh_windows_ui();
    crate::window::refresh();
}

/// `value` as it is written where numbers go in steps of `step`.
fn written(value: f32, step: f32) -> String {
    let places = (0..4).find(|&places| ((step * 10f32.powi(places)).fract()).min(1.0 - (step * 10f32.powi(places)).fract()) < 0.01).unwrap_or(4);
    let text = format!("{value:.*}", places as usize);
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_owned() } else { text }
}

/// A number as its slider says it: `50%`, `5 px`.
pub(super) fn with_unit(value: f32, step: f32, unit: &str) -> String {
    let gap = if unit.starts_with(char::is_alphabetic) { " " } else { "" };
    format!("{}{gap}{unit}", written(value, step))
}

/// The slider being dragged, and where it is.
static SLIDING: Mutex<Option<(&'static str, f32)>> = Mutex::new(None);

/// What the slider of the field `key` is at: under the mouse while it is
/// dragged, else what the field holds.
pub(super) fn slider_at(key: &str, low: f32, high: f32) -> f32 {
    let dragged = SLIDING.lock().unwrap_or_else(PoisonError::into_inner).filter(|(own, _)| *own == key).map(|(_, value)| value);
    let held = || field::text(key).trim().parse::<f32>().ok().filter(|value| value.is_finite());
    dragged.or_else(held).unwrap_or(low).clamp(low, high)
}

/// The slider of a plugin's field was moved to `value`, and let go or not.
/// Runs on Phoenix's UI thread.
pub(super) fn slid_to(key: &'static str, value: f32, done: bool) {
    let Some(Shape::Slider { low, high, step, .. }) = shape_of(key) else { return };
    let value = (low + ((value - low) / step).round() * step).clamp(low, high);
    *SLIDING.lock().unwrap_or_else(PoisonError::into_inner) = (!done).then_some((key, value));
    if done {
        give(key, &written(value, step));
    } else {
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
}

/// The same for a slider the host draws, which says how far `along` it is.
pub(super) fn slid_along(key: &'static str, along: f32, done: bool) {
    if let Some(Shape::Slider { low, high, .. }) = shape_of(key) {
        slid_to(key, low + along * (high - low), done);
    }
}

/// What Discord's colour picker is called for a plugin's field: the
/// field's key follows.
pub(super) const PICKED: &str = "picked:";

/// The colour field whose picker is open.
static PICKING: Mutex<Option<&'static str>> = Mutex::new(None);

pub(super) fn picking(key: &str) -> bool {
    *PICKING.lock().unwrap_or_else(PoisonError::into_inner) == Some(key)
}

/// Opens the picker of the colour field `key`, or closes it.
pub(super) fn pick(key: &'static str) {
    let mut open = PICKING.lock().unwrap_or_else(PoisonError::into_inner);
    *open = if *open == Some(key) { None } else { Some(key) };
}

/// The colour in the field `key`, `0xRRGGBBAA`.
pub(super) fn colour_at(key: &str) -> Option<u32> {
    crate::theme::parse_color(field::text(key).trim())
}

/// The colour picker of a plugin's field was moved to `colour`
/// (`0xRRGGBB`), and let go or not. Runs on Phoenix's UI thread.
pub(super) fn picked(name: &'static str, colour: u32, done: bool) {
    let Some(key) = name.strip_prefix(PICKED) else { return };
    let text = format!("#{:06x}", colour & 0xff_ffff);
    if done {
        give(key, &text);
    } else {
        field::set_text(key, &text);
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
}

/// The font named `name` was taken from the dropdown of the field `key`.
pub(super) fn take_font(key: &str, name: &str) {
    give(key, name);
}

/// The IDs in `text`, however they are parted, each once.
pub(crate) fn ids(text: &str) -> Vec<u64> {
    let mut found: Vec<u64> = Vec::new();
    for id in text.split(|letter: char| !letter.is_ascii_digit()).filter(|run| run.len() >= 15).filter_map(|run| run.parse().ok()) {
        if !found.contains(&id) {
            found.push(id);
        }
    }
    found
}

fn joined(ids: &[u64]) -> String {
    ids.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
}

/// Puts `id` in the list the field `key` holds, or takes it out.
pub(super) fn list(key: &str, id: u64, on: bool) {
    let mut ids = ids(&field::text(key));
    ids.retain(|&own| own != id);
    if on {
        ids.push(id);
    }
    give(key, &joined(&ids));
}

/// The most a table holds, in bytes, as the plugin's own text may.
pub(crate) const MAX_TABLE: usize = 32 * 1024;

/// The key of a cell of the table the field `key` holds.
pub(super) fn cell(key: &str, row: usize, column: usize) -> String {
    format!("{key}{CELL_END}{row}{CELL_END}{column}")
}

/// The table, row and column of a cell's key.
fn cell_of(key: &str) -> Option<(&str, usize, usize)> {
    let mut parts = key.split(CELL_END);
    Some((parts.next()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The rows of a table's text, each with `columns` cells.
pub(super) fn rows(text: &str, columns: usize) -> Vec<Vec<String>> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split(ROW_END)
        .map(|row| {
            let mut cells: Vec<String> = row.split(CELL_END).take(columns).map(str::to_owned).collect();
            cells.resize(columns, String::new());
            cells
        })
        .collect()
}

/// The text of `rows`, without those at the end that are empty.
fn table(rows: &[Vec<String>]) -> String {
    let text = rows.iter().map(|cells| cells.join(&CELL_END.to_string())).collect::<Vec<_>>().join(&ROW_END.to_string());
    text.trim_end_matches([ROW_END, CELL_END]).to_owned()
}

/// Shows a table's text in its cells: every row's, and the empty one's
/// after them.
pub(super) fn fill(key: &str, text: &str, columns: usize) {
    let rows = rows(text, columns);
    for row in 0..=rows.len() {
        for column in 0..columns {
            field::set_text(&cell(key, row, column), rows.get(row).map_or("", |cells| cells[column].as_str()));
        }
    }
}

/// `text` with `typed` in one cell. `None` where that is more than a table
/// holds.
fn with_cell(text: &str, columns: usize, row: usize, column: usize, typed: &str) -> Option<String> {
    let mut rows = rows(text, columns);
    if rows.len() <= row {
        rows.resize(row + 1, vec![String::new(); columns]);
    }
    *rows[row].get_mut(column)? = typed.chars().map(|letter| if letter.is_control() { ' ' } else { letter }).collect();
    Some(table(&rows)).filter(|text| text.len() <= MAX_TABLE)
}

/// Whether `key` is a table's cell, which then has `typed` in it: the
/// plugin is told of the table.
pub(super) fn write_cell(key: &str, typed: &str) -> bool {
    let Some((own, row, column)) = cell_of(key) else { return false };
    let Some(Shape::Table(columns)) = shape_of(own) else { return true };
    let text = field::text(own);
    let text = with_cell(&text, columns.len(), row, column, typed).unwrap_or(text);
    fill(own, &text, columns.len());
    give(own, &text);
    true
}

/// Takes a row out of the table the field `key` holds.
pub(super) fn drop_row(key: &str, row: usize) {
    let Some(Shape::Table(columns)) = shape_of(key) else { return };
    let mut rows = rows(&field::text(key), columns.len());
    if row < rows.len() {
        rows.remove(row);
        let text = table(&rows);
        fill(key, &text, columns.len());
        give(key, &text);
    }
}

/// The page of each table that has more rows than [`SHOWN`], by its key.
static PAGE: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());

/// The most rows of a table drawn at once: each cell is a field, and a page
/// has only so many places for them.
pub(super) const SHOWN: usize = 40;

/// Which rows of the table `key` are shown, of `count` with the empty one.
pub(super) fn page(key: &str, count: usize) -> (usize, usize) {
    let pages = count.div_ceil(SHOWN).max(1);
    let page = PAGE.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(own, _)| *own == key).map_or(0, |(_, page)| *page);
    (page.min(pages - 1), pages)
}

/// Shows another page of a long table.
pub(super) fn turn(key: &'static str, page: usize) {
    let mut turned = PAGE.lock().unwrap_or_else(PoisonError::into_inner);
    turned.retain(|(own, _)| *own != key);
    turned.push((key, page));
}

/// What an ID on a list is called; the ID itself until its name is known.
fn name_of(who: Who, id: u64) -> String {
    let person = || events::user(id).map(|(name, _)| name);
    let channel = || events::channel_title(id);
    let server = || events::server_name(id);
    ((who.people || who.blocked).then(person).flatten())
        .or_else(|| (who.chats || who.channels).then(channel).flatten())
        .or_else(|| who.servers.then(server).flatten())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// Who is on the list `text`, by name. One whose name is not known yet is
/// asked for, and the page drawn again once it is.
pub(super) fn listed(who: Who, text: &str) -> Vec<(u64, String)> {
    events::learn_names();
    let listed: Vec<(u64, String)> = ids(text).into_iter().map(|id| (id, name_of(who, id))).collect();
    for (id, name) in &listed {
        if *name == id.to_string() {
            events::ask_name(*id, who.people || who.blocked, who.chats || who.channels, super::native::redraw_soon);
        }
    }
    listed
}

/// The most a list offers: Phoenix's dropdown makes a row of each.
const MOST_OFFERED: usize = 600;

/// Who can be put on the list `text`: friends and those the account has a
/// DM with, those it blocked, conversations, servers. In order of name, no
/// two the same.
pub(super) fn offered(who: Who, text: &str) -> Vec<(u64, String)> {
    let taken = ids(text);
    let mut offered = Vec::new();
    if who.people {
        offered.extend(events::people());
    }
    if who.blocked {
        offered.extend(events::blocked());
    }
    if who.chats || who.channels {
        // A DM is who it is with, where people can be picked.
        offered.extend(events::conversations(who.chats && !who.people, who.chats, who.channels));
    }
    if who.servers {
        offered.extend(events::servers());
    }
    offered.retain(|(id, name)| !name.trim().is_empty() && !taken.contains(id));
    offered.sort_by_cached_key(|(id, name)| (name.to_lowercase(), *id));
    offered.truncate(MOST_OFFERED);
    let mut count: HashMap<String, usize> = HashMap::new();
    for (_, name) in &offered {
        *count.entry(name.clone()).or_default() += 1;
    }
    for (id, name) in &mut offered {
        if count.get(name.as_str()).is_some_and(|&same| same > 1) {
            *name = format!("{name} ({id})");
        }
    }
    offered
}

/// The menu items the lists on `plugin`'s page name are shown from now on,
/// each ticked for what its list holds.
pub(super) fn offer_in_menus(plugin: &str, items: &[PageItem]) {
    let lists = items
        .iter()
        .filter_map(|item| match item {
            PageItem::Input { id, value, look, .. } => match look.shape {
                Shape::Who(who) if !look.menu.is_empty() => {
                    let kinds = [(who.people || who.blocked, MENU_USER), (who.channels, MENU_CHANNEL), (who.servers, MENU_GUILD)];
                    Some(menus::List {
                        row: id.clone(),
                        label: look.menu.clone(),
                        menus: kinds.iter().filter(|(on, _)| *on).map(|(_, kind)| *kind).collect(),
                        ids: ids(value).into_iter().collect(),
                    })
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    menus::set_lists(plugin, lists);
}

/// A list's item was clicked in the menu of `id`, which was on the list or
/// not. Runs on a thread of its own.
pub(crate) fn clicked_in_menu(plugin: &str, row: &str, id: u64, on: bool) {
    list(&input_key(plugin, 0, row), id, on);
}

/// `text` with who and what it mentions by name: `<@id>` for a person,
/// `<#id>` for a conversation.
pub(super) fn named(text: &str) -> Cow<'_, str> {
    if !text.contains("<@") && !text.contains("<#") {
        return Cow::Borrowed(text);
    }
    events::learn_names();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("<@").into_iter().chain(rest.find("<#")).min() {
        let (before, mention) = rest.split_at(at);
        out.push_str(before);
        let id = mention.find('>').and_then(|end| Some((end, mention[2..end].parse::<u64>().ok()?)));
        rest = match id {
            Some((end, id)) => {
                let people = mention.starts_with("<@");
                out.push_str(&name_of(Who { people, channels: !people, ..Who::default() }, id));
                &mention[end + 1..]
            }
            None => {
                out.push_str(&mention[..2]);
                &mention[2..]
            }
        };
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_is_read_and_written_back() {
        for text in ["", "slider 0 100 1 %", "slider 0.5 2 0.1", "colour", "colour optional", "font", "people", "blocked", "people chats", "channels servers"] {
            let shape = Shape::parse(text).unwrap_or_else(|| panic!("{text:?} is a shape"));
            assert_eq!(String::from(shape), text);
        }
        for text in ["slider", "slider 1 0 1", "slider 0 1 0", "slider 0 1 nan", "slider 0 1 0.1 a b", "colour red", "people roles", "knob"] {
            assert_eq!(Shape::parse(text), None, "{text:?} is no shape");
        }
    }

    #[test]
    fn a_table_is_written_a_cell_at_a_time() {
        assert_eq!(Shape::parse("table Find|Replace with"), Some(Shape::Table(vec!["Find".into(), "Replace with".into()])));
        assert_eq!(String::from(Shape::parse("table Find | Replace with").unwrap()), "table Find|Replace with");
        for text in ["table", "table a||b", "table a|b|c|d|e"] {
            assert_eq!(Shape::parse(text), None, "{text:?} is no table");
        }
        let one = with_cell("", 2, 0, 0, "brb").unwrap();
        let one = with_cell(&one, 2, 0, 1, "be right back").unwrap();
        assert_eq!(rows(&one, 2), [["brb", "be right back"]]);
        // Another row, and the first one emptied: the second keeps its place.
        let two = with_cell(&one, 2, 1, 0, "a\tb").unwrap();
        let two = with_cell(&with_cell(&two, 2, 0, 0, "").unwrap(), 2, 0, 1, "").unwrap();
        assert_eq!(rows(&two, 2), [["", ""], ["a b", ""]]);
        assert_eq!(with_cell(&two, 2, 1, 0, "").unwrap(), "");
        assert_eq!(with_cell(&one, 2, 1, 0, &"a".repeat(MAX_TABLE)), None);
        assert_eq!(cell_of(&cell("item:a.b:0:rules", 3, 1)), Some(("item:a.b:0:rules", 3, 1)));
        assert_eq!(cell_of("item:a.b:0:rules"), None);
    }

    #[test]
    fn a_long_table_is_shown_a_page_at_a_time() {
        assert_eq!(page("short", 1), (0, 1));
        turn("long", 5);
        assert_eq!(page("long", SHOWN * 3), (2, 3));
        assert_eq!(page("long", 1), (0, 1));
    }

    #[test]
    fn a_number_is_written_as_its_steps_are() {
        assert_eq!(written(50.0, 1.0), "50");
        assert_eq!(written(100.0, 10.0), "100");
        assert_eq!(written(1.2000001, 0.1), "1.2");
        assert_eq!(written(1.0, 0.05), "1");
        assert_eq!(written(0.35, 0.05), "0.35");
        assert_eq!(with_unit(50.0, 1.0, "%"), "50%");
        assert_eq!(with_unit(5.0, 1.0, "px"), "5 px");
        assert_eq!(with_unit(5.0, 1.0, ""), "5");
    }

    #[test]
    fn ids_are_found_however_they_are_parted() {
        let two = vec![123_456_789_012_345_678, 223_456_789_012_345_678];
        assert_eq!(ids("123456789012345678, 223456789012345678"), two);
        assert_eq!(ids("<@123456789012345678>\n223456789012345678 123456789012345678"), two);
        assert_eq!(ids("nobody, 12"), Vec::<u64>::new());
        assert_eq!(ids(&joined(&two)), two);
    }

    #[test]
    fn what_is_not_a_mention_stays_as_it_is() {
        assert_eq!(named("a < b"), "a < b");
        assert_eq!(named("<@nobody> and <#"), "<@nobody> and <#");
        // Not known: its ID.
        assert_eq!(named("To <@123456789012345678>"), "To 123456789012345678");
    }
}
