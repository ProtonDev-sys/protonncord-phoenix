//! A list to search and pick from by keyboard, drawn on a surface over
//! Phoenix's window (`protoncord.overlay`), as CommandPalette's is. Typing
//! narrows the list, the arrows move, Enter picks and Escape closes; a
//! click on a row picks it too.

use protoncord_phoenix_api::{
    Align, CONFLICT, Drawing, EVENT_READY, Host, Input, LogLevel, OVERLAY_EVENT_BLUR, OVERLAY_EVENT_CLICK, OVERLAY_EVENT_KEY,
    OVERLAY_EVENT_TEXT, OVERLAY_EVENT_WHEEL, OverlayEvent, Placement, Shortcut, Spot, Status, Text, event_bit,
};
use std::sync::{Mutex, PoisonError};

/// A palette on a surface of its own: opened, told of the surface's events,
/// and closed.
pub struct Shown {
    host: Host,
    surface: &'static str,
    palette: Mutex<Option<Palette>>,
}

impl Shown {
    pub fn new(host: Host, surface: &'static str) -> Self {
        Self { host, surface, palette: Mutex::new(None) }
    }

    pub fn is_open(&self) -> bool {
        self.palette.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Shows a palette of `entries`, in place of one already open.
    pub fn open(&self, placeholder: &str, entries: Vec<Entry>) -> Result<(), Status> {
        let overlay = self.host.overlay()?;
        let palette = Palette::new(placeholder, entries);
        overlay.show(self.surface, &palette.placement())?;
        overlay.draw(self.surface, &palette.drawing())?;
        self.host.log(LogLevel::INFO, &format!("opened the palette with {} entries", palette.entries.len()));
        *self.palette.lock().unwrap_or_else(PoisonError::into_inner) = Some(palette);
        Ok(())
    }

    pub fn close(&self) {
        if self.palette.lock().unwrap_or_else(PoisonError::into_inner).take().is_some()
            && let Ok(overlay) = self.host.overlay()
        {
            let _ = overlay.hide(self.surface);
        }
    }

    /// Takes an event on the palette's surface. Returns the ID of the entry
    /// the user picked, once the palette is closed.
    pub fn event(&self, event: &OverlayEvent<'_>) -> Option<String> {
        if event.surface != self.surface {
            return None;
        }
        let mut palette = self.palette.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = palette.as_mut()?.event(event);
        let overlay = self.host.overlay().ok()?;
        match outcome {
            Outcome::Nothing => None,
            Outcome::Redraw => {
                let palette = palette.as_ref()?;
                let _ = overlay.show(self.surface, &palette.placement());
                let _ = overlay.draw(self.surface, &palette.drawing());
                None
            }
            Outcome::Close => {
                *palette = None;
                let _ = overlay.hide(self.surface);
                None
            }
            Outcome::Chosen(id) => {
                *palette = None;
                let _ = overlay.hide(self.surface);
                Some(id)
            }
        }
    }
}

/// Has the host follow Discord's events, which it does only while some
/// plugin subscribes, so `Events::lookup` knows the account's channels and
/// servers. Nothing is done with the events.
pub fn follow_names(host: Host) -> Result<(), Status> {
    host.events()?.subscribe(event_bit(EVENT_READY), |_| {})
}

/// Gives the plugin the one shortcut `id`, on the chord the user set in
/// the option `keys`. Returns what to tell the user when it was not taken.
pub fn set_chord(host: Host, id: &str, keys: &str, title: &str) -> Option<String> {
    let set = host.shortcuts().and_then(|shortcuts| shortcuts.set(&[Shortcut { id, keys, title }]));
    match set {
        Ok(()) => None,
        Err(CONFLICT) => Some(format!("{keys} is kept for Windows, text editing or another plugin. Choose other keys.")),
        Err(_) => Some(format!("{keys} is not keys a shortcut can be: Ctrl or Alt, maybe Shift, and one key.")),
    }
}

/// The palette's width, a row's height and the most rows shown at once.
pub const WIDTH: f32 = 560.0;
const ROW: f32 = 40.0;
const ROWS: usize = 8;
/// The search line and the hint line under the rows.
const SEARCH: f32 = 56.0;
const FOOT: f32 = 32.0;
/// The longest query kept.
const LONGEST: usize = 100;

/// One thing the palette lists.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    /// A word or two on the right: what kind of thing it is.
    pub detail: String,
}

impl Entry {
    pub fn new(id: impl Into<String>, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { id: id.into(), title: title.into(), detail: detail.into() }
    }
}

/// What an event did to the palette.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Nothing,
    /// It changed: draw it again, and place it again for its new height.
    Redraw,
    /// The user closed it.
    Close,
    /// The user picked the entry with this ID.
    Chosen(String),
}

/// How well `query` matches `text`, lower being better: the whole of it,
/// its start, the start of a word, anywhere, or its letters in order.
pub fn score(query: &str, text: &str) -> Option<u8> {
    let (query, text) = (query.trim().to_lowercase(), text.to_lowercase());
    if query.is_empty() {
        return Some(4);
    }
    if text == query {
        return Some(0);
    }
    if text.starts_with(&query) {
        return Some(1);
    }
    if let Some(at) = text.find(&query) {
        let before = text[..at].chars().next_back();
        return Some(if before.is_none_or(|c| !c.is_alphanumeric()) { 2 } else { 3 });
    }
    let mut letters = text.chars();
    query.chars().filter(|c| !c.is_whitespace()).all(|wanted| letters.any(|c| c == wanted)).then_some(5)
}

pub struct Palette {
    entries: Vec<Entry>,
    placeholder: String,
    query: String,
    /// The entries that match, best first, as indices into `entries`.
    shown: Vec<usize>,
    selected: usize,
    /// The first row in view.
    top: usize,
}

impl Palette {
    pub fn new(placeholder: impl Into<String>, entries: Vec<Entry>) -> Self {
        let mut palette =
            Self { entries, placeholder: placeholder.into(), query: String::new(), shown: Vec::new(), selected: 0, top: 0 };
        palette.narrow();
        palette
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// The entry the arrows are on.
    pub fn selected(&self) -> Option<&Entry> {
        self.shown.get(self.selected).map(|&at| &self.entries[at])
    }

    /// The entries that match the query, best first.
    pub fn shown(&self) -> impl Iterator<Item = &Entry> {
        self.shown.iter().map(|&at| &self.entries[at])
    }

    fn narrow(&mut self) {
        let mut scored: Vec<(u8, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(at, entry)| score(&self.query, &entry.title).map(|score| (score, at)))
            .collect();
        scored.sort();
        self.shown = scored.into_iter().map(|(_, at)| at).collect();
        self.selected = 0;
        self.top = 0;
    }

    fn select(&mut self, at: usize) {
        if self.shown.is_empty() {
            return;
        }
        self.selected = at.min(self.shown.len() - 1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + ROWS {
            self.top = self.selected + 1 - ROWS;
        }
    }

    /// Moves the selection by `step`, round from one end to the other.
    fn step(&mut self, step: isize) {
        let count = self.shown.len() as isize;
        if count > 0 {
            self.select((self.selected as isize + step).rem_euclid(count) as usize);
        }
    }

    /// Takes a key, text, a click or the wheel on the palette's surface.
    pub fn event(&mut self, event: &OverlayEvent<'_>) -> Outcome {
        match event.kind {
            OVERLAY_EVENT_KEY => self.key(&event.key().unwrap_or_default(), event.held("ctrl"), event.held("shift")),
            OVERLAY_EVENT_TEXT => {
                let text = event.text("text").unwrap_or_default();
                if text.chars().any(char::is_control) || self.query.chars().count() >= LONGEST {
                    return Outcome::Nothing;
                }
                self.query.push_str(&text);
                self.narrow();
                Outcome::Redraw
            }
            OVERLAY_EVENT_CLICK => {
                let (_, y) = event.point().unwrap_or_default();
                let row = ((y - SEARCH) / ROW).floor();
                if row < 0.0 || row as usize >= ROWS.min(self.shown.len() - self.top.min(self.shown.len())) {
                    return Outcome::Nothing;
                }
                self.select(self.top + row as usize);
                self.selected().map_or(Outcome::Nothing, |entry| Outcome::Chosen(entry.id.clone()))
            }
            OVERLAY_EVENT_WHEEL => {
                self.step(if event.delta() > 0 { -1 } else { 1 });
                Outcome::Redraw
            }
            OVERLAY_EVENT_BLUR => Outcome::Close,
            _ => Outcome::Nothing,
        }
    }

    fn key(&mut self, key: &str, ctrl: bool, shift: bool) -> Outcome {
        match key {
            "Escape" => return Outcome::Close,
            "Enter" => return self.selected().map_or(Outcome::Nothing, |entry| Outcome::Chosen(entry.id.clone())),
            "Up" => self.step(-1),
            "Down" => self.step(1),
            "Tab" => self.step(if shift { -1 } else { 1 }),
            "PageUp" => self.select(self.selected.saturating_sub(ROWS)),
            "PageDown" => self.select(self.selected + ROWS),
            "Home" => self.select(0),
            "End" => self.select(usize::MAX),
            "Backspace" if ctrl => {
                self.query.clear();
                self.narrow();
            }
            "Backspace" => {
                if self.query.pop().is_none() {
                    return Outcome::Nothing;
                }
                self.narrow();
            }
            _ => return Outcome::Nothing,
        }
        Outcome::Redraw
    }

    /// How tall the palette is for the rows it shows now.
    pub fn height(&self) -> f32 {
        SEARCH + ROW * self.shown.len().clamp(1, ROWS) as f32 + 8.0 + FOOT
    }

    /// Near the top of Phoenix's window, in the middle, taking the keyboard.
    pub fn placement(&self) -> Placement {
        Placement::window(Spot::Top, WIDTH, self.height()).offset(0.0, 72.0).input(Input::Keyboard)
    }

    pub fn drawing(&self) -> Drawing {
        let height = self.height();
        let mut drawing = Drawing::new();
        drawing.rect(0.0, 0.0, WIDTH, height, 8.0, "#2b2d31");
        drawing.outline([0.5, 0.5, WIDTH - 1.0, height - 1.0], 8.0, "#ffffff1f", 1.0);
        // The search line: what was typed, or what to type.
        let typed = if self.query.is_empty() {
            Text::new(&self.placeholder, 20.0, 16.0, WIDTH - 40.0, 24.0).color("#949ba4")
        } else {
            Text::new(&self.query, 20.0, 16.0, WIDTH - 40.0, 24.0).color("#f2f3f5")
        };
        drawing.text(typed.size(17.0).valign(Align::Center));
        drawing.line((12.0, SEARCH - 4.0), (WIDTH - 12.0, SEARCH - 4.0), "#ffffff14", 1.0);
        if self.shown.is_empty() {
            drawing.text(
                Text::new("Nothing matches", 20.0, SEARCH, WIDTH - 40.0, ROW).color("#949ba4").size(15.0).valign(Align::Center),
            );
        }
        for (row, &at) in self.shown.iter().enumerate().skip(self.top).take(ROWS) {
            let entry = &self.entries[at];
            let y = SEARCH + (row - self.top) as f32 * ROW;
            if row == self.selected {
                drawing.rect(8.0, y + 2.0, WIDTH - 16.0, ROW - 4.0, 4.0, "#404249");
            }
            let colour = if row == self.selected { "#ffffff" } else { "#dbdee1" };
            drawing.text(Text::new(&entry.title, 20.0, y, WIDTH - 180.0, ROW).color(colour).size(15.0).valign(Align::Center));
            drawing.text(
                Text::new(&entry.detail, WIDTH - 160.0, y, 140.0, ROW)
                    .color("#949ba4")
                    .size(12.0)
                    .align(Align::End)
                    .valign(Align::Center),
            );
        }
        drawing.text(
            Text::new("\u{2191}\u{2193} to move \u{b7} Enter to open \u{b7} Esc to close", 20.0, height - FOOT, WIDTH - 40.0, FOOT - 6.0)
                .color("#949ba4")
                .size(12.0)
                .valign(Align::Center),
        );
        drawing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> String {
        format!(r#"{{"key":"{name}","ctrl":false,"shift":false,"alt":false}}"#)
    }

    fn event(kind: u32, json: &str) -> OverlayEvent<'_> {
        OverlayEvent { kind, surface: "palette", json }
    }

    #[test]
    fn matches_are_ranked() {
        assert_eq!(score("prot", "Protonn"), Some(1));
        assert_eq!(score("protonn", "Protonn"), Some(0));
        assert_eq!(score("gen", "off topic general"), Some(2));
        assert_eq!(score("pic", "off topic"), Some(3));
        assert_eq!(score("otg", "off topic general"), Some(5));
        assert_eq!(score("xyz", "Protonn"), None);
    }

    #[test]
    fn typing_narrows_and_keys_move_and_pick() {
        let entries = vec![
            Entry::new("1", "Protonnn", "Direct message"),
            Entry::new("2", "Protonn", "Direct message"),
            Entry::new("3", "general", "Channel"),
        ];
        let mut palette = Palette::new("Search", entries);
        assert_eq!(palette.shown().count(), 3);
        for c in ["p", "r", "o", "t", "o", "n", "n"] {
            assert_eq!(palette.event(&event(OVERLAY_EVENT_TEXT, &format!(r#"{{"text":"{c}"}}"#))), Outcome::Redraw);
        }
        // The exact name comes first.
        assert_eq!(palette.selected().map(|entry| entry.id.as_str()), Some("2"));
        assert_eq!(palette.event(&event(OVERLAY_EVENT_KEY, &key("Down"))), Outcome::Redraw);
        assert_eq!(palette.selected().map(|entry| entry.id.as_str()), Some("1"));
        // Round to the top again.
        palette.event(&event(OVERLAY_EVENT_KEY, &key("Down")));
        assert_eq!(palette.event(&event(OVERLAY_EVENT_KEY, &key("Enter"))), Outcome::Chosen("2".into()));
        palette.event(&event(OVERLAY_EVENT_KEY, &key("Backspace")));
        assert_eq!(palette.query(), "proton");
        assert_eq!(palette.event(&event(OVERLAY_EVENT_KEY, &key("Escape"))), Outcome::Close);
        assert_eq!(palette.event(&event(OVERLAY_EVENT_BLUR, "{}")), Outcome::Close);
    }

    #[test]
    fn a_click_picks_its_row_and_the_palette_fits_its_rows() {
        let entries: Vec<Entry> = (0..20).map(|n| Entry::new(n.to_string(), format!("entry {n}"), "")).collect();
        let mut palette = Palette::new("Search", entries);
        assert_eq!(palette.height(), SEARCH + ROW * 8.0 + 8.0 + FOOT);
        let click = format!(r#"{{"x":40,"y":{},"button":"left"}}"#, SEARCH + ROW * 2.0 + 5.0);
        assert_eq!(palette.event(&event(OVERLAY_EVENT_CLICK, &click)), Outcome::Chosen("2".into()));
        palette.event(&event(OVERLAY_EVENT_KEY, &key("End")));
        assert_eq!(palette.selected().map(|entry| entry.id.as_str()), Some("19"));
        assert!(palette.drawing().json().contains(r#""text":"entry 19""#));
        assert!(!palette.drawing().json().contains(r#""text":"entry 0""#), "scrolled past the top");
        let mut empty = Palette::new("Search", Vec::new());
        assert_eq!(empty.height(), SEARCH + ROW + 8.0 + FOOT);
        assert!(empty.drawing().json().contains("Nothing matches"));
        assert_eq!(empty.event(&event(OVERLAY_EVENT_KEY, &key("Enter"))), Outcome::Nothing);
    }
}
