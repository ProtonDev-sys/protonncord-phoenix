//! Suggestions: what is being typed at the caret, what may complete it,
//! best first, and the list shown above the message box to pick from.

use crate::{
    blocks::{Block, Language, blocks},
    text::{is_word, line_start, word_start},
    words::{self, Kind},
};
use crate::look::Look;
use protoncord_phoenix_api::{Align, Drawing, Input, Placement, Spot, Text};

/// Where the caret is, for what to suggest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Anywhere in code: keywords, globals, the message's words.
    Code,
    /// After `object` and a separator such as `.`.
    Member,
    /// In `GetService("`.
    Service,
    /// In `#include <`.
    Header,
}

/// What is being typed at the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub place: Place,
    /// Where the word being typed starts, in bytes: a suggestion replaces
    /// it up to the caret.
    pub start: usize,
    pub typed: String,
    pub object: String,
    pub separator: &'static str,
}

impl Context {
    /// The character that started a member list, for a language server.
    pub fn trigger(&self) -> Option<char> {
        match (self.place, self.typed.is_empty()) {
            (Place::Member, true) => self.separator.chars().last(),
            (Place::Service, true) => Some('"'),
            (Place::Header, true) => Some('<'),
            _ => None,
        }
    }
}

pub fn context(text: &str, caret: usize, block: &Block, language: Language) -> Context {
    let start = word_start(text, caret).max(block.start);
    let typed = text[start..caret].to_owned();
    let before = &text[block.start..start];
    let line = &text[line_start(text, start).max(block.start)..start];
    let with = |place, separator: &'static str| {
        let ends = before.len() - separator.len();
        let object_start = word_start(text, block.start + ends).max(block.start);
        let object = text[object_start..block.start + ends].to_owned();
        Context { place, start, typed: typed.clone(), object, separator }
    };
    if language == Language::Luau && (before.ends_with("GetService(\"") || before.ends_with("GetService('")) {
        return Context { place: Place::Service, start, typed, object: String::new(), separator: "" };
    }
    if matches!(language, Language::C | Language::Cpp) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#include") && (trimmed.ends_with('<') || trimmed.ends_with('"')) {
            return Context { place: Place::Header, start, typed, object: String::new(), separator: "" };
        }
    }
    for separator in ["::", "->", ".", ":"] {
        if before.ends_with(separator) {
            let fits = match separator {
                "::" => matches!(language, Language::Cpp | Language::Rust),
                "->" => matches!(language, Language::C | Language::Cpp),
                ":" => language == Language::Luau,
                _ => true,
            };
            // A number's decimal point is not a member.
            if fits && !(separator == "." && before[..before.len() - 1].ends_with(|c: char| c.is_ascii_digit())) {
                return with(Place::Member, separator);
            }
        }
    }
    Context { place: Place::Code, start, typed, object: String::new(), separator: "" }
}

/// One suggestion.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub insert: String,
    pub kind: Kind,
    pub detail: String,
    /// What is matched against what was typed.
    pub filter: String,
    /// The order a language server gave, when one did.
    pub sort: String,
}

impl Item {
    pub fn known(label: &str, kind: Kind, detail: &str) -> Self {
        Self {
            label: label.to_owned(),
            insert: label.to_owned(),
            kind,
            detail: detail.to_owned(),
            filter: label.to_owned(),
            sort: String::new(),
        }
    }
}

/// The words of the message's blocks in `language`, but the one being
/// typed: names the user wrote that are worth suggesting again.
pub fn message_words(text: &str, language_of: impl Fn(&Block) -> Option<Language>, language: Language, typing: usize) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for block in blocks(text).iter().filter(|block| language_of(block) == Some(language)) {
        let code = &text[block.start..block.end];
        let mut at = 0;
        for piece in code.split(|c: char| !is_word(c)) {
            let start = block.start + at;
            at += piece.len() + code[at + piece.len()..].chars().next().map_or(0, char::len_utf8);
            if piece.chars().count() < 3 || piece.starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            if (start..=start + piece.len()).contains(&typing) {
                continue;
            }
            if !found.iter().any(|word| word == piece) {
                found.push(piece.to_owned());
            }
            if found.len() >= 400 {
                return found;
            }
        }
    }
    found
}

/// What the plugin itself suggests for `context`: the language's own
/// words, and the message's.
pub fn known(language: Language, context: &Context, message: &[String]) -> Vec<Item> {
    let from = |list: Vec<words::Known>, detail: &str| -> Vec<Item> {
        list.into_iter().map(|(label, kind)| Item::known(label, kind, detail)).collect()
    };
    let mut items = match context.place {
        Place::Service => from(words::services(), ""),
        Place::Header => from(words::headers(language), ""),
        Place::Member => from(words::members(language, &context.object, context.separator), ""),
        Place::Code => from(words::globals(language), ""),
    };
    if matches!(context.place, Place::Code | Place::Member) {
        for word in message {
            if !items.iter().any(|item| item.label == *word) {
                items.push(Item::known(word, Kind::Word, ""));
            }
        }
    }
    items
}

/// How well `typed` matches `text`, lower being better: its start with
/// the same case, its start, the start of a word in it, anywhere, or its
/// letters in order.
pub fn score(typed: &str, text: &str) -> Option<u8> {
    if typed.is_empty() {
        return Some(2);
    }
    if text.starts_with(typed) {
        return Some(0);
    }
    let (lower_typed, lower) = (typed.to_lowercase(), text.to_lowercase());
    if lower.starts_with(&lower_typed) {
        return Some(1);
    }
    // The start of a word inside: after `_`, or a capital (camelCase).
    let chars: Vec<char> = text.chars().collect();
    for (at, c) in chars.iter().enumerate().skip(1) {
        let starts_word = chars[at - 1] == '_' || (c.is_uppercase() && chars[at - 1].is_lowercase());
        if starts_word && chars[at..].iter().collect::<String>().to_lowercase().starts_with(&lower_typed) {
            return Some(2);
        }
    }
    if typed.chars().count() < 2 {
        return None;
    }
    if lower.contains(&lower_typed) {
        return Some(3);
    }
    let mut letters = lower.chars();
    lower_typed.chars().all(|wanted| letters.any(|c| c == wanted)).then_some(4)
}

/// The suggestions that match `typed`, best first, without the one that
/// is already typed whole.
pub fn rank(pool: &[Item], typed: &str) -> Vec<Item> {
    let mut scored: Vec<(u8, usize, &Item)> = pool
        .iter()
        .filter(|item| item.insert != typed)
        .filter_map(|item| score(typed, &item.filter).map(|score| (score, item.kind == Kind::Word, item)))
        .map(|(score, word, item)| (score, usize::from(word), item))
        .collect();
    // Letters found only in order, scattered through a name, are noise
    // beside names that hold what was typed.
    if scored.iter().any(|(score, _, _)| *score < 4) {
        scored.retain(|(score, _, _)| *score < 4);
    }
    scored.sort_by(|a, b| {
        (a.0, a.1, &a.2.sort, a.2.label.len(), &a.2.label).cmp(&(b.0, b.1, &b.2.sort, b.2.label.len(), &b.2.label))
    });
    let mut out: Vec<Item> = Vec::new();
    for (_, _, item) in scored {
        if !out.iter().any(|other| other.label == item.label && other.insert == item.insert) {
            out.push(item.clone());
        }
        if out.len() >= 60 {
            break;
        }
    }
    out
}

/// The most rows shown at once.
const ROWS: usize = 8;
/// A row's height, the list's width and its padding, at Phoenix's own text
/// size.
const ROW: f32 = 30.0;
const WIDTH: f32 = 340.0;
const INSET: f32 = 5.0;
/// Where a label starts in its row.
const LABEL: f32 = 10.0;
/// Room around the list for its shadow.
const MARGIN: f32 = 14.0;
/// How far one character of code goes in the message box, at Phoenix's own
/// text size: gg sans mono at 14 pixels.
const CODE_ADVANCE: f32 = 8.1;

/// The list shown: what it suggests, which row is picked, and the word it
/// completes.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    /// Everything that may be suggested here, matched or not.
    pub pool: Vec<Item>,
    /// What matches what was typed, best first.
    pub shown: Vec<Item>,
    pub selected: usize,
    pub top: usize,
    /// Where the word starts, in bytes.
    pub start: usize,
    pub context: Context,
    pub look: Look,
}

impl Menu {
    pub fn new(pool: Vec<Item>, context: Context, look: Look) -> Self {
        let shown = rank(&pool, &context.typed);
        Self { pool, shown, selected: 0, top: 0, start: context.start, context, look }
    }

    /// Matches the list again to what is typed now.
    pub fn retype(&mut self, typed: &str) {
        let picked = self.shown.get(self.selected).map(|item| item.label.clone());
        self.shown = rank(&self.pool, typed);
        self.context.typed = typed.to_owned();
        self.selected = picked.and_then(|label| self.shown.iter().position(|item| item.label == label)).unwrap_or(0);
        self.top = self.top.min(self.selected);
        self.keep_in_view();
    }

    pub fn is_empty(&self) -> bool {
        self.shown.is_empty()
    }

    pub fn picked(&self) -> Option<&Item> {
        self.shown.get(self.selected)
    }

    fn keep_in_view(&mut self) {
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + ROWS {
            self.top = self.selected + 1 - ROWS;
        }
    }

    /// Moves the pick by `step`, round from one end to the other.
    pub fn step(&mut self, step: isize) {
        let count = self.shown.len() as isize;
        if count > 0 {
            self.selected = (self.selected as isize + step).rem_euclid(count) as usize;
            self.keep_in_view();
        }
    }

    pub fn scroll(&mut self, down: bool) {
        let most = self.shown.len().saturating_sub(ROWS);
        self.top = if down { (self.top + 1).min(most) } else { self.top.saturating_sub(1) };
    }

    /// Picks the row under the mouse, as Phoenix's lists do; whether that
    /// changed the pick.
    pub fn hover(&mut self, y: f32) -> bool {
        match self.row_at(y) {
            Some(row) if row != self.selected => {
                self.selected = row;
                true
            }
            _ => false,
        }
    }

    fn row(&self) -> f32 {
        (ROW * self.look.scale).round()
    }

    fn width(&self) -> f32 {
        (WIDTH * self.look.scale).round()
    }

    fn margin(&self) -> f32 {
        if self.look.shadow.is_some() { MARGIN } else { 0.0 }
    }

    fn rows(&self) -> usize {
        self.shown.len().clamp(1, ROWS)
    }

    /// The list's own height, without the room for its shadow.
    fn height(&self) -> f32 {
        self.row() * self.rows() as f32 + INSET * 2.0
    }

    /// The row under a point of the surface, as a number into `shown`.
    pub fn row_at(&self, y: f32) -> Option<usize> {
        let row = ((y - self.margin() - INSET) / self.row()).floor();
        (row >= 0.0).then(|| self.top + row as usize).filter(|row| *row < self.shown.len().min(self.top + ROWS))
    }

    /// Just above the message box, like Discord's own lists, with its
    /// labels starting under the word being typed, `column` characters
    /// into its line. It takes clicks and never the keyboard.
    pub fn placement(&self, field: (f32, f32, f32, f32), column: usize) -> Placement {
        let (x, y, width, _) = field;
        let margin = self.margin();
        let (list, height) = (self.width(), self.height());
        // A line longer than the box goes on under itself.
        let advance = CODE_ADVANCE * self.look.scale;
        let per_line = ((width - 2.0) / advance).floor().max(1.0) as usize;
        let into = (column % per_line) as f32 * advance;
        let left = (x + into - margin - INSET - LABEL).min(x + width - list - margin).max(x - margin - INSET - LABEL).max(0.0);
        let top = (y - 6.0 - height - margin).max(0.0);
        Placement::window(Spot::TopLeft, list + margin * 2.0, height + margin * 2.0).offset(left, top).input(Input::Clicks)
    }

    pub fn drawing(&self) -> Drawing {
        let look = &self.look;
        let (margin, list, height, row) = (self.margin(), self.width(), self.height(), self.row());
        let radius = look.radius;
        let mut drawing = Drawing::new();
        // A soft shadow under it, as under Phoenix's menus: layers each a
        // little wider and fainter, lower than the list.
        if let Some(shadow) = &look.shadow {
            const LAYERS: usize = 6;
            let layer = crate::look::scaled_alpha(shadow, 1.0 / LAYERS as f32).unwrap_or_else(|| "#0000000a".into());
            for step in 1..=LAYERS {
                let spread = step as f32 * (margin - 4.0) / LAYERS as f32;
                drawing.rect(
                    margin - spread,
                    margin - spread + 4.0,
                    list + spread * 2.0,
                    height + spread * 2.0 - 4.0,
                    radius + spread,
                    &layer,
                );
            }
        }
        drawing.rect(margin, margin, list, height, radius, &look.surface);
        drawing.outline([margin + 0.5, margin + 0.5, list - 1.0, height - 1.0], radius, &look.border, 1.0);
        let typed = self.context.typed.as_str();
        let size = 14.0 * look.scale;
        let detail_size = 12.0 * look.scale;
        let inner = list - INSET * 2.0;
        for (at, item) in self.shown.iter().enumerate().skip(self.top).take(ROWS) {
            let y = margin + INSET + (at - self.top) as f32 * row;
            if at == self.selected {
                drawing.rect(margin + INSET, y, inner, row, (radius - INSET).max(3.0).min(row / 2.0), &look.selected);
            }
            // The detail, such as a function's signature from a language
            // server, takes at most two fifths of the row, right-aligned.
            let detail = if item.detail.is_empty() { 0.0 } else { (inner * 0.4).round() };
            let label_x = margin + INSET + LABEL;
            let label_width = inner - LABEL * 2.0 - detail - if detail > 0.0 { 8.0 } else { 0.0 };
            drawing.text(
                Text::new(&item.label, label_x, y, label_width, row).font("code").size(size).color(look.kind(item.kind)).valign(Align::Center),
            );
            // What was typed, brighter, over the start of the label: the
            // code font gives every character the same width, so it falls
            // exactly on the same letters.
            if !typed.is_empty()
                && let Some(start) = item.label.get(..typed.len())
                && start.eq_ignore_ascii_case(typed)
            {
                drawing.text(Text::new(start, label_x, y, label_width, row).font("code").size(size).color(&look.strong).valign(Align::Center));
            }
            if detail > 0.0 {
                drawing.text(
                    Text::new(&item.detail, margin + INSET + inner - LABEL - detail, y, detail, row)
                        .size(detail_size)
                        .color(&look.muted)
                        .align(Align::End)
                        .valign(Align::Center),
                );
            }
        }
        // Where the rows shown are among all of them.
        let count = self.shown.len();
        if count > ROWS {
            let track = height - INSET * 2.0 - 4.0;
            let thumb = (track * ROWS as f32 / count as f32).max(18.0);
            let y = margin + INSET + 2.0 + (track - thumb) * self.top as f32 / (count - ROWS) as f32;
            drawing.rect(margin + list - 6.0, y, 3.0, thumb, 1.5, &look.scrollbar);
        }
        drawing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::at;

    fn context_at(text: &str, language: Language) -> Context {
        let caret = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        let block = at(&text, caret).unwrap();
        context(&text, caret, &block, language)
    }

    #[test]
    fn what_is_typed_is_found() {
        let found = context_at("```lua\nlocal x = math.fl|", Language::Luau);
        assert_eq!((found.place, found.typed.as_str(), found.object.as_str(), found.separator), (Place::Member, "fl", "math", "."));
        let found = context_at("```lua\ngame:|", Language::Luau);
        assert_eq!((found.place, found.object.as_str(), found.trigger()), (Place::Member, "game", Some(':')));
        let found = context_at("```lua\ngame:GetService(\"Rep|", Language::Luau);
        assert_eq!((found.place, found.typed.as_str()), (Place::Service, "Rep"));
        let found = context_at("```cpp\n#include <vec|", Language::Cpp);
        assert_eq!(found.place, Place::Header);
        let found = context_at("```cpp\nstd::|", Language::Cpp);
        assert_eq!((found.place, found.object.as_str(), found.separator), (Place::Member, "std", "::"));
        let found = context_at("```lua\nx = 1.|", Language::Luau);
        assert_eq!(found.place, Place::Code, "a decimal point");
        let found = context_at("```py\nfor x in ra|", Language::Python);
        assert_eq!((found.place, found.typed.as_str(), found.start), (Place::Code, "ra", 15));
    }

    #[test]
    fn suggestions_are_ranked() {
        assert_eq!(score("Get", "GetService"), Some(0));
        assert_eq!(score("get", "GetService"), Some(1));
        assert_eq!(score("serv", "GetService"), Some(2));
        assert_eq!(score("rvi", "GetService"), Some(3));
        assert_eq!(score("gsv", "GetService"), Some(4));
        assert_eq!(score("x", "GetService"), None);
        let pool = vec![
            Item::known("WaitForChild", Kind::Method, ""),
            Item::known("Wait", Kind::Method, ""),
            Item::known("wait", Kind::Function, ""),
            Item::known("waiter", Kind::Word, ""),
        ];
        let ranked = rank(&pool, "Wait");
        let ranked: Vec<&str> = ranked.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(ranked, ["WaitForChild", "wait", "waiter"], "the word typed whole is not suggested");
    }

    #[test]
    fn message_words_are_collected() {
        let text = "```lua\nlocal playerCount = 0\nplayerC\n```\n```py\npython_only = 1\n```";
        let typing = text.find("playerC\n").unwrap() + 7;
        let words = message_words(text, |block| Some(Language::named(&block.word)), Language::Luau, typing);
        assert!(words.contains(&"playerCount".to_owned()));
        assert!(words.contains(&"local".to_owned()));
        assert!(!words.contains(&"playerC".to_owned()), "the word being typed");
        assert!(!words.contains(&"python_only".to_owned()), "another language's block");
    }

    #[test]
    fn the_list_scrolls_and_picks() {
        let pool: Vec<Item> = (0..20).map(|n| Item::known(&format!("item{n:02}"), Kind::Variable, "")).collect();
        let context = Context { place: Place::Code, start: 0, typed: "it".into(), object: String::new(), separator: "" };
        let mut menu = Menu::new(pool, context, Look::default());
        assert_eq!(menu.shown.len(), 20);
        menu.step(-1);
        assert_eq!((menu.selected, menu.top), (19, 12));
        assert_eq!(menu.row_at(MARGIN + INSET + ROW * 7.5), Some(19));
        assert!(menu.hover(MARGIN + INSET + ROW * 6.5));
        assert_eq!(menu.selected, 18);
        menu.step(1);
        // The row picked stays picked as more is typed.
        menu.retype("item1");
        // item10 to item19; item01 has the letters only scattered.
        assert_eq!(menu.shown.len(), 10);
        assert_eq!(menu.picked().map(|item| item.label.as_str()), Some("item19"));
        assert!(menu.drawing().json().contains("item"));
    }

    #[test]
    fn the_list_opens_under_the_word() {
        let pool = vec![Item::known("print", Kind::Function, "")];
        let context = Context { place: Place::Code, start: 0, typed: "pr".into(), object: String::new(), separator: "" };
        let menu = Menu::new(pool, context, Look::default());
        // Four characters in, the label starts where the word does.
        let placed = menu.placement((100.0, 500.0, 600.0, 60.0), 4);
        assert!((placed.x - (100.0 + 4.0 * CODE_ADVANCE - MARGIN - INSET - LABEL)).abs() < 0.01, "{placed:?}");
        // Above the box, and never past its right end.
        assert!((placed.y + placed.height - MARGIN - 494.0).abs() < 0.01, "{placed:?}");
        let placed = menu.placement((100.0, 500.0, 600.0, 60.0), 70);
        assert!((placed.x - (100.0 + 600.0 - WIDTH - MARGIN)).abs() < 0.01, "{placed:?}");
    }
}
