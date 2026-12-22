//! A plugin's window: text with buttons under it, or a line of text to
//! type, over Phoenix's window as one of Discord's own dialogs.
//!
//! The line under the title says whose it is. The host writes it, so a
//! window cannot pass for one of Discord's or for the host's question,
//! which has none; and the question is asked over every window. Escape, a
//! click beside a window and its cross close it, and Enter presses nothing
//! until the user moved to a button, but for the line of text, which it
//! accepts.
//!
//! Text that is too long for the window scrolls, and can be selected and
//! copied.

use super::{
    Command, Picture, Pointer, Shape,
    dialog::{
        self, Buttons, Dialog, Ended, HEADING, HEADING_LINE, Heard, Look, MARGIN, PADDING, TEXT, TEXT_LINE, WIDTH, block, inside, line,
        outline, words,
    },
    measure,
    text::{Text, lines_of},
};
use crate::{
    desktop::{Outcome, Titled},
    settings::field::{Entry, Presses, word_at},
};
use std::{
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// How often the plugin is asked whether it still wants its window.
const ASKED: Duration = Duration::from_millis(450);

/// How wide a window with a lot in it is, where there is room, and how
/// narrow one is at the least.
const WIDER: f32 = 600.0;
const NARROWEST: f32 = 300.0;
/// The tallest a window is.
const TALLEST: f32 = 640.0;
/// Text taller than this is a lot.
const LONG: f32 = 12.0 * TEXT_LINE;
/// The least of a text, and of a picture, there is any use in showing.
const LEAST_TEXT: f32 = 3.0 * TEXT_LINE;
const LEAST_PICTURE: f32 = 80.0;

/// Between what is on the card, one under the other.
const GAP: f32 = 16.0;
const SOURCE_LINE: f32 = 18.0;
/// The cross, and the box a click on it lands in.
const CROSS: f32 = 28.0;
const FIELD: f32 = 40.0;
/// What a field keeps clear at each side of its text.
const INSET: f32 = 12.0;
const TYPED: measure::TextStyle = measure::TextStyle { size: 16.0, ..TEXT };
/// How far a notch of the wheel scrolls.
const NOTCH: f32 = 3.0 * TEXT_LINE;
/// The picture's ID, among the window's own.
const PICTURE: u32 = 1;

/// What the mouse, still down, has hold of.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hold {
    Text,
    /// The scroll bar, this far down it.
    Bar(f32),
}

/// A text being read: how it is broken into lines, how far it is scrolled,
/// and what of it is selected, from where to where.
struct Reading {
    text: Text,
    lines: Vec<Range<usize>>,
    /// Where it is on the card.
    view: [f32; 4],
    scroll: f32,
    from: usize,
    to: usize,
    hold: Option<Hold>,
    /// Where the mouse was last, while it holds something.
    mouse: (f32, f32),
    presses: Presses,
}

impl Reading {
    fn new(text: Text) -> Self {
        Self {
            text,
            lines: Vec::new(),
            view: [0.0; 4],
            scroll: 0.0,
            from: 0,
            to: 0,
            hold: None,
            mouse: (0.0, 0.0),
            presses: Presses::default(),
        }
    }

    /// How tall all of it is.
    fn tall(&self) -> f32 {
        self.lines.len() as f32 * TEXT_LINE
    }

    fn furthest(&self) -> f32 {
        (self.tall() - self.view[3]).max(0.0)
    }

    /// Scrolls to `to`, or as near as there is text. Whether it moved.
    fn scroll_to(&mut self, to: f32) -> bool {
        let to = to.clamp(0.0, self.furthest());
        std::mem::replace(&mut self.scroll, to) != to
    }

    /// The scroll bar, where all of the text is not in view.
    fn bar(&self) -> Option<[f32; 4]> {
        let [left, top, width, height] = self.view;
        let furthest = self.furthest();
        (furthest > 0.0).then(|| {
            let long = (height * height / self.tall()).max(28.0).min(height);
            [left + width + 9.0, top + (height - long) * self.scroll / furthest, 6.0, long]
        })
    }

    /// Whether a point is where the scroll bar takes the mouse: the whole
    /// height of the text, a little wider than it is drawn.
    fn on_bar(&self, x: f32, y: f32) -> bool {
        let [left, top, width, height] = self.view;
        self.bar().is_some() && inside([left + width + 4.0, top, 18.0, height], x, y)
    }

    /// The place between two characters nearest to a point.
    fn pointed(&self, x: f32, y: f32) -> usize {
        let down = (y - self.view[1] + self.scroll) / TEXT_LINE;
        if down < 0.0 {
            return 0;
        }
        match self.lines.get(down as usize) {
            Some(line) => self.text.nearest(line.clone(), x - self.view[0]),
            None => self.text.chars.len(),
        }
    }

    fn selection(&self) -> Range<usize> {
        self.from.min(self.to)..self.from.max(self.to)
    }

    fn select(&mut self, range: Range<usize>) {
        (self.from, self.to) = (range.start, range.end);
    }

    /// The button pressed on the text or its scroll bar: a quick second
    /// press selects the word there, a third its line.
    fn press(&mut self, x: f32, y: f32, shift: bool) {
        self.mouse = (x, y);
        self.hold = None;
        if let Some(bar) = self.bar().filter(|_| self.on_bar(x, y)) {
            let into = y - bar[1];
            // Beside the bar, it comes to the mouse.
            self.hold = Some(Hold::Bar(if (0.0..bar[3]).contains(&into) { into } else { bar[3] / 2.0 }));
            self.drag(x, y);
            return;
        }
        let at = self.pointed(x, y);
        match self.presses.count(x, y) {
            1 => {
                self.to = at;
                if !shift {
                    self.from = at;
                }
                self.hold = Some(Hold::Text);
            }
            2 => self.select(word_at(&self.text.chars, at)),
            _ => {
                let breaks = |character: &char| *character == '\n';
                let start = self.text.chars[..at].iter().rposition(breaks).map_or(0, |before| before + 1);
                let end = self.text.chars[at..].iter().position(breaks).map_or(self.text.chars.len(), |after| at + after);
                self.select(start..end);
            }
        }
    }

    /// The mouse moved while it holds something. `None` when it does not.
    fn drag(&mut self, x: f32, y: f32) -> Option<bool> {
        let hold = self.hold?;
        self.mouse = (x, y);
        let [_, top, _, height] = self.view;
        Some(match hold {
            Hold::Bar(into) => {
                let long = self.bar().map_or(height, |bar| bar[3]);
                self.scroll_to((y - into - top) / (height - long).max(1.0) * self.furthest())
            }
            Hold::Text => {
                // Past the edge, more of the text comes into view.
                let scrolled = if y < top {
                    self.scroll_to(self.scroll - TEXT_LINE)
                } else if y > top + height {
                    self.scroll_to(self.scroll + TEXT_LINE)
                } else {
                    false
                };
                let to = self.pointed(x, y.clamp(top, top + height));
                scrolled | (std::mem::replace(&mut self.to, to) != to)
            }
        })
    }

    /// What Ctrl+C copies: what is selected, or all of it, which is then
    /// seen selected.
    fn copied(&mut self) -> String {
        if self.selection().is_empty() {
            self.select(0..self.text.chars.len());
        }
        self.text.string(self.selection())
    }

    /// A key that reads on or copies. `None` for any other.
    fn key(&mut self, key: &str, control: bool) -> Option<bool> {
        let page = (self.view[3] - TEXT_LINE).max(TEXT_LINE);
        Some(match key {
            "C" | "Insert" if control => {
                let text = self.copied();
                if !text.is_empty() {
                    crate::desktop::set_clipboard_text(crate::window::handle(), &text);
                }
                true
            }
            "A" if control => {
                self.select(0..self.text.chars.len());
                true
            }
            "Up" => self.scroll_to(self.scroll - NOTCH),
            "Down" => self.scroll_to(self.scroll + NOTCH),
            "PageUp" => self.scroll_to(self.scroll - page),
            "PageDown" => self.scroll_to(self.scroll + page),
            "Home" => self.scroll_to(0.0),
            "End" => self.scroll_to(f32::MAX),
            _ => return None,
        })
    }

    /// The lines in view, those at its edges whole: what is past it is
    /// drawn over.
    fn draw(&self, look: &Look, drawn: &mut Vec<Command>) {
        let [left, top, _, height] = self.view;
        let selection = self.selection();
        let first = (self.scroll / TEXT_LINE) as usize;
        for (at, line) in self.lines.iter().enumerate().skip(first) {
            let y = top + at as f32 * TEXT_LINE - self.scroll;
            if y >= top + height {
                break;
            }
            let across = |to: usize| left + self.text.width(line.start..to);
            let (from, to) = (selection.start.max(line.start), selection.end.min(line.end));
            if from < to {
                drawn.push(block([across(from), y, across(to) - across(from), TEXT_LINE], 3.0, look.selection));
            }
            for (part, mark) in self.text.parts(line.clone()) {
                let text = self.text.string(part.clone());
                if text.trim().is_empty() {
                    continue;
                }
                let (x, wide) = (across(part.start), self.text.width(part));
                if mark.code {
                    drawn.push(block([x - 2.0, y + 1.0, wide + 4.0, TEXT_LINE - 2.0], 4.0, look.pill));
                }
                let fill = if mark.bold || mark.code { look.strong } else { look.text };
                // In a box a little wider than it is, so it is never cut
                // short.
                drawn.push(words(&text, [x, y, wide + 8.0, TEXT_LINE], mark.style(), 0, fill));
                if mark.struck {
                    let middle = y + TEXT_LINE / 2.0 + 1.0;
                    drawn.push(self::line([x, middle], [x + wide, middle], fill, 1.0));
                }
            }
        }
    }
}

/// What a window is for.
enum Content {
    Read(Reading),
    Type(Entry),
}

/// Where everything on the card is.
#[derive(Clone, Default)]
struct Laid {
    size: (f32, f32),
    heading: Vec<String>,
    /// The line that says whose it is.
    source: [f32; 4],
    cross: [f32; 4],
    /// The field, for a line of text.
    field: [f32; 4],
    picture: Option<[f32; 4]>,
}

struct Window {
    title: String,
    source: String,
    content: Content,
    /// How large its picture is, if it has one.
    picture: Option<(f32, f32)>,
    buttons: Buttons,
    look: Look,
    laid: Laid,
    /// The width and the most height it was laid out for.
    fitted: Option<(f32, f32)>,
    on_cross: bool,
    pointer: Pointer,
}

/// Where a point is, of what is on the card.
#[derive(Clone, Copy, PartialEq)]
enum Spot {
    Beside,
    Cross,
    Button(usize),
    Content,
    Bar,
    Card,
}

impl Window {
    fn new(whose: &Titled<'_>, content: Content, buttons: Buttons, look: Look) -> Self {
        let owner = format!("{} plugin", whose.plugin);
        // One without a title has whose it is for one.
        let (title, source) =
            if whose.title.is_empty() { (owner, String::new()) } else { (whose.title.to_owned(), owner) };
        Self {
            title,
            source,
            content,
            picture: None,
            buttons,
            look,
            laid: Laid::default(),
            fitted: None,
            on_cross: false,
            pointer: Pointer::Arrow,
        }
    }

    /// Text to read, with `labels` under it, or a button that closes it.
    /// A button by itself is the main one; of several, nothing says which.
    fn reading(whose: &Titled<'_>, text: &str, markdown: bool, labels: &[&str], look: Look) -> Self {
        let labels = if labels.is_empty() { &["Close"][..] } else { labels };
        let buttons = labels.iter().map(|label| ((*label).to_owned(), labels.len() == 1)).collect();
        Self::new(whose, Content::Read(Reading::new(Text::new(text, markdown))), Buttons::new(buttons), look)
    }

    /// A line of text to type, and the button that accepts it.
    fn asking(whose: &Titled<'_>, accept: &str, look: Look) -> Self {
        let entry = Entry::new(|text| measure::drawn(text, TYPED));
        let buttons = Buttons::new(vec![("Cancel".to_owned(), false), (accept.to_owned(), true)]);
        Self::new(whose, Content::Type(entry), buttons, look)
    }

    /// Lays everything out on a card `width` wide and at most `tallest`
    /// tall. `None` when it does not fit, else whether it has a lot in it.
    fn lay_out(&mut self, width: f32, tallest: f32) -> Option<bool> {
        let left = MARGIN + PADDING;
        let room = width - 2.0 * PADDING;
        let mut down = MARGIN + PADDING;
        let heading = lines_of(&self.title, HEADING, room - CROSS);
        down += heading.len() as f32 * HEADING_LINE;
        let source = [left, down + 2.0, room, if self.source.is_empty() { 0.0 } else { SOURCE_LINE }];
        down = source[1] + source[3] + GAP;
        // The buttons are put under what is over them once that is known,
        // a little further from it than the rest is apart.
        let foot = 4.0 + self.buttons.place(left, 4.0, room) + PADDING;
        let mut spare = (MARGIN + tallest - down - foot).floor();
        let mut lot = !self.buttons.fit(room);
        let (mut field, mut picture) = ([0.0; 4], None);
        match &mut self.content {
            Content::Type(entry) => {
                if spare < FIELD + GAP {
                    return None;
                }
                field = [left, down, room, FIELD];
                entry.fit(room - 2.0 * INSET);
                down += FIELD + GAP;
            }
            Content::Read(reading) => {
                let lines = reading.text.lines(room);
                let tall = lines.len() as f32 * TEXT_LINE;
                let after = if tall > 0.0 { GAP } else { 0.0 };
                let least = tall.min(LEAST_TEXT);
                // What does not fit scrolls, by lines: its first and last in
                // view are whole.
                let seen = |spare: f32| if tall <= spare { tall } else { (spare / TEXT_LINE).floor() * TEXT_LINE };
                spare -= after;
                if let Some((wide, high)) = self.picture {
                    // The picture has what a few lines of the text leave
                    // it, and the text what the picture does.
                    let most = spare - GAP - least;
                    if most < high.min(LEAST_PICTURE) {
                        return None;
                    }
                    lot |= wide > room;
                    let scale = (room / wide).min(most / high).min(1.0);
                    let (wide, high) = ((wide * scale).floor().max(1.0), (high * scale).floor().max(1.0));
                    spare -= high + GAP;
                    picture = Some([left + ((room - wide) / 2.0).floor(), down + seen(spare) + after, wide, high]);
                }
                let view = seen(spare);
                if view < least {
                    return None;
                }
                lot |= tall > LONG || view < tall;
                // What was at the top of it stays there.
                let scroll = if reading.lines == lines {
                    reading.scroll
                } else {
                    let top = reading.lines.get((reading.scroll / TEXT_LINE) as usize).map_or(0, |line| line.start);
                    lines.iter().rposition(|line| line.start <= top).unwrap_or(0) as f32 * TEXT_LINE
                };
                (reading.lines, reading.view) = (lines, [left, down, room, view]);
                reading.scroll_to(scroll);
                down += view + after + picture.map_or(0.0, |[_, _, _, high]| high + GAP);
            }
        }
        for area in &mut self.buttons.areas {
            area[1] += down;
        }
        self.laid = Laid {
            size: (width, down + foot - MARGIN),
            heading,
            source,
            // Level with the title, as far from the card's edge as it.
            cross: [left + room - CROSS + 6.0, MARGIN + PADDING - 1.0, CROSS, CROSS],
            field,
            picture,
        };
        Some(lot)
    }

    fn spot(&self, x: f32, y: f32) -> Spot {
        let content = match &self.content {
            Content::Read(reading) if reading.on_bar(x, y) => return Spot::Bar,
            Content::Read(reading) => reading.view,
            Content::Type(_) => self.laid.field,
        };
        if !dialog::on_card(self.laid.size, x, y) {
            Spot::Beside
        } else if inside(self.laid.cross, x, y) {
            Spot::Cross
        } else if let Some(at) = self.buttons.at(x, y) {
            Spot::Button(at)
        } else if inside(content, x, y) {
            Spot::Content
        } else {
            Spot::Card
        }
    }

    /// The mouse moved while it holds some of the content. `None` when it
    /// does not.
    fn drag(&mut self, x: f32, y: f32) -> Option<bool> {
        match &mut self.content {
            Content::Read(reading) => reading.drag(x, y),
            Content::Type(entry) => entry.drag(x - self.laid.field[0] - INSET),
        }
    }

    /// The mouse is over `spot`. Whether anything lights or stops.
    fn over(&mut self, spot: Spot) -> bool {
        self.pointer = match spot {
            Spot::Cross | Spot::Button(_) => Pointer::Hand,
            Spot::Content => Pointer::Text,
            _ => Pointer::Arrow,
        };
        let lit = if let Spot::Button(at) = spot { Some(at) } else { None };
        let cross = spot == Spot::Cross;
        self.buttons.light(lit) | (std::mem::replace(&mut self.on_cross, cross) != cross)
    }

    fn draw_heading(&self, drawn: &mut Vec<Command>) {
        let (look, laid) = (&self.look, &self.laid);
        let left = MARGIN + PADDING;
        let mut down = MARGIN + PADDING;
        for text in &laid.heading {
            drawn.push(words(text, [left, down, laid.size.0 - 2.0 * PADDING, HEADING_LINE], HEADING, 0, look.strong));
            down += HEADING_LINE;
        }
        drawn.push(words(&self.source, laid.source, measure::TextStyle { size: 13.0, ..TEXT }, 0, look.muted));
        let [x, y, ..] = laid.cross;
        if self.on_cross {
            drawn.push(block(laid.cross, 6.0, look.pill));
        }
        let (near, far) = (9.0, CROSS - 9.0);
        let stroke = if self.on_cross { look.strong } else { look.muted };
        drawn.push(line([x + near, y + near], [x + far, y + far], stroke, 1.75));
        drawn.push(line([x + far, y + near], [x + near, y + far], stroke, 1.75));
    }

    fn draw_field(&self, entry: &Entry, drawn: &mut Vec<Command>) {
        let (look, area) = (&self.look, self.laid.field);
        let typing = self.buttons.focused.is_none();
        drawn.push(block(area, 8.0, look.field));
        let (edge, width) = if typing { (look.field_edge[0], 1.5) } else { (look.field_edge[1], 1.0) };
        drawn.push(outline(area, 8.0, edge, width));
        let seen = entry.seen();
        let left = area[0] + INSET;
        if let Some((from, to)) = seen.selected {
            drawn.push(block([left + from, area[1] + 9.0, to - from, FIELD - 18.0], 3.0, look.selection));
        }
        drawn.push(words(&seen.text, [left, area[1], area[2] - INSET, FIELD], TYPED, 0, look.text));
        if typing && seen.selected.is_none() {
            drawn.push(block([left + seen.caret, area[1] + 10.0, 1.5, FIELD - 20.0], 0.0, look.text));
        }
    }
}

impl Dialog for Window {
    type Answer = Outcome;

    fn fit(&mut self, most: (f32, f32)) -> bool {
        let tallest = most.1.min(TALLEST);
        let before = self.fitted.take();
        // As narrow as it can be, unless it has a lot in it.
        for width in [WIDTH.min(most.0), WIDER.min(most.0)] {
            if width < NARROWEST {
                break;
            }
            if let Some(lot) = self.lay_out(width, tallest) {
                self.fitted = Some((width, tallest));
                if !lot {
                    return true;
                }
            }
        }
        // The width tried last may be one it did not fit; where it fits none,
        // it stays as it was.
        let fits = self.fitted.is_some();
        self.fitted = self.fitted.or(before);
        if let Some((width, tallest)) = self.fitted {
            self.lay_out(width, tallest);
        }
        fits
    }

    fn size(&self) -> (f32, f32) {
        self.laid.size
    }

    fn drawing(&self) -> Vec<Command> {
        let mut drawn = dialog::card(self.laid.size, &self.look);
        match &self.content {
            Content::Read(reading) => {
                reading.draw(&self.look, &mut drawn);
                if let Some(bar) = reading.bar() {
                    // The lines at the view's edges end where it does.
                    let [left, top, width, height] = reading.view;
                    let over = |y: f32| block([left - 4.0, y, width + 12.0, TEXT_LINE], 0.0, self.look.card);
                    drawn.push(over(top - TEXT_LINE));
                    drawn.push(over(top + height));
                    let held = matches!(reading.hold, Some(Hold::Bar(_)));
                    drawn.push(block(bar, 3.0, dialog::faded(self.look.text, if held { 0.4 } else { 0.22 })));
                }
            }
            Content::Type(entry) => self.draw_field(entry, &mut drawn),
        }
        if let Some(area) = self.laid.picture {
            let shape = Shape::Image { id: PICTURE, area, source: None, radius: 8.0 };
            drawn.push(Command { shape, fill: None, stroke: None, width: 1.0, opacity: 1.0, rotate: 0.0 });
        }
        self.draw_heading(&mut drawn);
        self.buttons.draw(&self.look, &mut drawn);
        drawn
    }

    fn hear(&mut self, heard: &Heard, deaf: bool) -> (bool, Option<Outcome>) {
        const CLOSED: (bool, Option<Outcome>) = (false, Some(Outcome::Closed));
        // What only reads, selects or types is no answer, and is taken from
        // the first.
        match heard {
            Heard::Moved { x, y, held } => {
                if *held && let Some(changed) = self.drag(*x, *y) {
                    return (changed, None);
                }
                let spot = self.spot(*x, *y);
                return (self.over(spot), None);
            }
            Heard::Left => return (self.over(Spot::Beside), None),
            Heard::Released => {
                match &mut self.content {
                    Content::Read(reading) => reading.hold = None,
                    Content::Type(entry) => entry.release(),
                }
                return (true, None);
            }
            Heard::Wheeled(notches) => {
                let Content::Read(reading) = &mut self.content else { return (false, None) };
                return (reading.scroll_to(reading.scroll - notches * NOTCH), None);
            }
            Heard::Typed(text) => {
                let Content::Type(entry) = &mut self.content else { return (false, None) };
                return (self.buttons.focused.is_none() && entry.typed(text), None);
            }
            Heard::Pressed { x, y, shift } if matches!(self.spot(*x, *y), Spot::Content | Spot::Bar) => {
                match &mut self.content {
                    Content::Read(reading) => reading.press(*x, *y, *shift),
                    Content::Type(entry) => {
                        self.buttons.focused = None;
                        entry.press(x - self.laid.field[0] - INSET, *y, *shift);
                    }
                }
                return (true, None);
            }
            Heard::Key { key, control, shift, alt } => {
                // AltGr is Ctrl and Alt together, and types a character.
                let control = *control && !*alt;
                let changed = match &mut self.content {
                    Content::Read(reading) => reading.key(key, control),
                    Content::Type(entry) if self.buttons.focused.is_none() => entry.key(key, control, *shift),
                    Content::Type(_) => None,
                };
                if let Some(changed) = changed {
                    return (changed, None);
                }
            }
            _ => {}
        }
        if deaf {
            return (false, None);
        }
        let (changed, pressed) = match heard {
            Heard::Beside => return CLOSED,
            Heard::Pressed { x, y, .. } => match self.spot(*x, *y) {
                Spot::Beside | Spot::Cross => return CLOSED,
                Spot::Button(at) => self.buttons.press(Some(at)),
                _ => (false, None),
            },
            Heard::Key { key, shift, alt, .. } => {
                let field = matches!(self.content, Content::Type(_));
                match key.as_str() {
                    "Escape" => return CLOSED,
                    "F4" if *alt => return CLOSED,
                    // The last button is the one that accepts the text.
                    "Enter" if field && self.buttons.focused.is_none() => {
                        let last = self.buttons.areas.len() - 1;
                        self.buttons.press(Some(last))
                    }
                    key => self.buttons.key(key, *shift, field),
                }
            }
            _ => (false, None),
        };
        (changed, pressed.map(Outcome::Button))
    }

    fn pressed(&self) -> bool {
        self.buttons.pressed.is_some()
    }

    fn tick(&mut self) -> bool {
        // The text goes on scrolling while the mouse is held past its edge.
        let Content::Read(reading) = &mut self.content else { return false };
        let ((x, y), [_, top, _, height]) = (reading.mouse, reading.view);
        reading.hold == Some(Hold::Text) && !(top..=top + height).contains(&y) && reading.drag(x, y).unwrap_or(false)
    }

    fn hints(&self) -> (Pointer, Option<(f32, f32)>) {
        let caret = match &self.content {
            Content::Type(entry) => {
                let [left, top, _, height] = self.laid.field;
                Some((left + INSET + entry.seen().caret, top + height - 10.0))
            }
            Content::Read(_) => None,
        };
        (self.pointer, caret)
    }
}

/// Shows `window` and waits for it to end. `None` where there is no room
/// for it, or no window of Phoenix's.
fn open(window: &mut Window, whose: &Titled<'_>, picture: Option<Picture>, active: &dyn Fn() -> bool) -> Option<Ended<Outcome>> {
    // Each window opened is over the ones before it.
    static NEXT: AtomicU64 = AtomicU64::new(super::WINDOWS);
    let owner = NEXT.fetch_add(1, Ordering::Relaxed);
    if let Some(picture) = picture {
        super::put_picture(owner, PICTURE, picture);
    }
    let ended = dialog::run(owner, &whose.whole(), window, ASKED, active);
    // The picture of one that was not shown.
    super::revoke(owner);
    ended
}

/// Shows a plugin's text with `labels` under it as buttons, or one that
/// closes it, and `picture` between them. `None` where there is no room for
/// it, or no window of Phoenix's.
pub(crate) fn show(
    whose: &Titled<'_>,
    text: &str,
    markdown: bool,
    labels: &[&str],
    picture: Option<Picture>,
    active: &dyn Fn() -> bool,
) -> Option<Outcome> {
    let mut window = Window::reading(whose, text, markdown, labels, Look::now());
    window.picture = picture.as_ref().map(|picture| (picture.width as f32, picture.height as f32));
    Some(match open(&mut window, whose, picture, active)? {
        Ended::Unwanted => Outcome::Invalidated,
        Ended::Answered(Outcome::Button(_)) if labels.is_empty() => Outcome::Closed,
        // No button counts once the plugin does not want its window.
        Ended::Answered(Outcome::Button(_)) if !active() => Outcome::Invalidated,
        Ended::Answered(outcome) => outcome,
    })
}

/// Asks for a line of text, accepted with a button labelled `accept`. `None`
/// as [`show`]; `Some(None)` when the user closed it, or it is no longer
/// wanted.
pub(crate) fn ask_for_text(whose: &Titled<'_>, accept: &str, active: &dyn Fn() -> bool) -> Option<Option<String>> {
    let mut window = Window::asking(whose, accept, Look::now());
    let ended = open(&mut window, whose, None, active)?;
    let Content::Type(entry) = &window.content else { return None };
    Some((ended == Ended::Answered(Outcome::Button(1)) && active()).then(|| entry.text()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOSE: Titled<'static> = Titled { title: "Timestamp", plugin: "SendTimestamps" };
    /// The largest card a small window of Discord's has room for, and a
    /// usual one's.
    const SMALL: (f32, f32) = (752.0, 388.0);
    const USUAL: (f32, f32) = (1232.0, 688.0);

    fn shown(text: &str, labels: &[&str], most: (f32, f32)) -> Window {
        let mut window = Window::reading(&WHOSE, text, true, labels, Look::now());
        assert!(window.fit(most), "{labels:?} in {most:?}");
        window
    }

    fn asked(most: (f32, f32)) -> Window {
        let mut window = Window::asking(&WHOSE, "Next", Look::now());
        assert!(window.fit(most));
        window
    }

    fn reading(window: &mut Window) -> &mut Reading {
        match &mut window.content {
            Content::Read(reading) => reading,
            Content::Type(_) => panic!("a line of text is asked for"),
        }
    }

    fn typed(window: &Window) -> String {
        match &window.content {
            Content::Type(entry) => entry.text(),
            Content::Read(_) => panic!("nothing is asked for"),
        }
    }

    fn key(window: &mut Window, key: &str) -> (bool, Option<Outcome>) {
        window.hear(&Heard::Key { key: key.into(), control: false, shift: false, alt: false }, false)
    }

    fn press(window: &mut Window, [x, y, width, height]: [f32; 4], deaf: bool) -> (bool, Option<Outcome>) {
        window.hear(&Heard::Pressed { x: x + width / 2.0, y: y + height / 2.0, shift: false }, deaf)
    }

    /// Everything is on the card, and nothing on it over something else.
    fn check(window: &Window, most: (f32, f32)) {
        let (width, height) = window.size();
        assert!(width <= most.0 && height <= most.1, "{width}x{height} in {most:?}");
        let (right, foot) = (MARGIN + width - PADDING, MARGIN + height - PADDING);
        let content = match &window.content {
            Content::Read(reading) => reading.view,
            Content::Type(_) => window.laid.field,
        };
        let mut over = window.laid.source;
        for area in [content].into_iter().chain(window.laid.picture).filter(|area| area[3] > 0.0) {
            assert!(area[1] >= over[1] + over[3], "{area:?} is over {over:?}");
            assert!(area[0] >= MARGIN + PADDING - 0.5 && area[0] + area[2] <= right + 0.5, "{area:?} is not on the card");
            over = area;
        }
        for area in &window.buttons.areas {
            assert!(area[1] >= over[1] + over[3], "{area:?} is over {over:?}");
            assert!(area[0] >= MARGIN + PADDING - 0.5 && area[0] + area[2] <= right + 0.5 && area[1] + area[3] <= foot + 0.5);
        }
        // No line of the title goes under the cross.
        for text in &window.laid.heading {
            let wide = *measure::drawn(text, HEADING).last().unwrap();
            assert!(MARGIN + PADDING + wide <= window.laid.cross[0], "{text}");
        }
    }

    #[test]
    fn everything_is_on_the_card_in_any_window() {
        let long = "A line that goes on for a while, longer than the window is wide, and is broken.\n".repeat(60);
        let labels = ["Time", "Date", "Date and time", "Relative", "A label about as long as a label may be."];
        let title = "A title as long as a plugin may give one, which is more than fits a line, or even two of them, wherever it is shown";
        for most in [SMALL, USUAL, (NARROWEST, 420.0), (2000.0, 1300.0)] {
            for text in ["", "Short.", &long] {
                for count in 0..=labels.len() {
                    check(&shown(text, &labels[..count], most), most);
                }
            }
            let mut titled = Window::reading(&Titled { title, plugin: "SendTimestamps" }, &long, false, &[], Look::now());
            assert!(titled.fit(most));
            check(&titled, most);
            check(&asked(most), most);
        }
        // Where there is no room for it, it is not shown.
        for most in [(NARROWEST - 1.0, 600.0), (600.0, 150.0)] {
            assert!(!Window::reading(&WHOSE, &long, false, &[], Look::now()).fit(most));
            assert!(!Window::asking(&WHOSE, "Next", Look::now()).fit(most));
        }
        // One that shows already stays as it was.
        let mut window = shown(&long, &labels, USUAL);
        let before = window.drawing();
        assert!(!window.fit((600.0, 150.0)));
        assert_eq!(window.drawing(), before);
    }

    #[test]
    fn a_window_is_as_wide_as_what_is_in_it_needs() {
        assert_eq!(shown("Short.", &["Copy"], USUAL).size().0, WIDTH);
        // Four buttons on a row need more, and so does a long text.
        assert_eq!(shown("Short.", &["Time", "Date", "Date and time", "Relative"], USUAL).size().0, WIDER);
        let long = "line\n".repeat(20);
        assert_eq!(shown(&long, &[], USUAL).size().0, WIDER);
        assert_eq!(shown(&long, &[], (500.0, 688.0)).size().0, 500.0);
        assert!(shown(&long.repeat(10), &[], (2000.0, 2000.0)).size().1 <= TALLEST);
    }

    #[test]
    fn a_window_says_whose_it_is() {
        let drawn = |window: &Window| -> Vec<String> {
            let texts = window.drawing().into_iter().filter_map(|command| match command.shape {
                Shape::Text { text, .. } if !text.is_empty() => Some(text),
                _ => None,
            });
            texts.collect()
        };
        assert_eq!(drawn(&shown("Now", &["Time"], USUAL)), ["Now", "Timestamp", "SendTimestamps plugin", "Time"]);
        assert_eq!(drawn(&asked(USUAL)), ["Timestamp", "SendTimestamps plugin", "Cancel", "Next"]);
        // Whatever the plugin calls it, or does not.
        let mut untitled = Window::reading(&Titled { title: "", ..WHOSE }, "", false, &[], Look::now());
        assert!(untitled.fit(USUAL));
        assert_eq!(drawn(&untitled), ["SendTimestamps plugin", "Close"]);
    }

    #[test]
    fn a_picture_is_under_the_text_and_as_large_as_there_is_room_for() {
        let long = "line\n".repeat(40);
        for (picture, most) in [((64.0, 64.0), USUAL), ((512.0, 512.0), USUAL), ((4096.0, 1024.0), SMALL), ((300.0, 3000.0), USUAL)] {
            for text in ["", "Someone", &long] {
                let mut window = Window::reading(&WHOSE, text, false, &["Open in browser", "Copy link"], Look::now());
                window.picture = Some(picture);
                assert!(window.fit(most), "{picture:?} in {most:?}");
                check(&window, most);
                let [_, _, width, height] = window.laid.picture.unwrap();
                assert!(width <= picture.0 && height <= picture.1);
                let (shape, natural) = (width / height, picture.0 / picture.1);
                assert!((shape - natural).abs() < 0.05 * natural, "{width}x{height} of {picture:?}");
            }
        }
    }

    #[test]
    fn escape_the_cross_and_a_click_beside_it_close_a_window() {
        for mut window in [shown("Text", &["One", "Two"], USUAL), asked(USUAL)] {
            let cross = window.laid.cross;
            // Not in its first moment.
            assert_eq!(press(&mut window, cross, true), (false, None));
            assert_eq!(window.hear(&Heard::Beside, true), (false, None));
            assert_eq!(press(&mut window, cross, false).1, Some(Outcome::Closed));
            assert_eq!(window.hear(&Heard::Beside, false).1, Some(Outcome::Closed));
            // Its shadow is beside it.
            assert_eq!(press(&mut window, [2.0, 2.0, 1.0, 1.0], false).1, Some(Outcome::Closed));
            assert_eq!(key(&mut window, "Escape").1, Some(Outcome::Closed));
            // On the card but on nothing.
            let title = [MARGIN + PADDING, MARGIN + PADDING, 40.0, 20.0];
            assert_eq!(press(&mut window, title, false), (false, None));
        }
    }

    #[test]
    fn a_button_is_pressed_by_the_mouse_or_once_the_keyboard_is_on_it() {
        let mut window = shown("Text", &["One", "Two"], USUAL);
        let second = window.buttons.areas[1];
        assert_eq!(press(&mut window, second, true), (false, None));
        assert_eq!(key(&mut window, "Enter"), (false, None));
        assert_eq!(key(&mut window, "Space"), (false, None));
        assert_eq!(press(&mut window, second, false), (true, Some(Outcome::Button(1))));
        let mut window = shown("Text", &["One", "Two"], USUAL);
        assert_eq!(key(&mut window, "Tab"), (true, None));
        assert_eq!(key(&mut window, "Enter"), (true, Some(Outcome::Button(0))));
        assert!(window.pressed());
    }

    #[test]
    fn a_line_is_typed_and_accepted_with_enter() {
        let mut window = asked(USUAL);
        // What is typed at once is not lost; an answer that soon is.
        assert_eq!(window.hear(&Heard::Typed("a b".into()), true), (true, None));
        let enter = Heard::Key { key: "Enter".into(), control: false, shift: false, alt: false };
        assert_eq!(window.hear(&enter, true), (false, None));
        assert_eq!(key(&mut window, "Space"), (false, None));
        assert_eq!(key(&mut window, "Backspace"), (true, None));
        assert_eq!(typed(&window), "a ");
        assert_eq!(window.hear(&enter, false), (true, Some(Outcome::Button(1))));
        // Tab goes to the buttons, where Enter presses the one it is on and
        // nothing is typed, and back to the text.
        let mut window = asked(USUAL);
        key(&mut window, "Tab");
        assert_eq!(window.hear(&Heard::Typed("x".into()), false), (false, None));
        assert_eq!(key(&mut window, "Enter"), (true, Some(Outcome::Button(0))));
        key(&mut window, "Tab");
        key(&mut window, "Tab");
        assert_eq!(window.hear(&Heard::Typed("x".into()), false), (true, None));
        // A click in the field does too.
        key(&mut window, "Tab");
        let field = window.laid.field;
        assert_eq!(press(&mut window, field, false), (true, None));
        window.hear(&Heard::Typed("y".into()), false);
        assert_eq!(typed(&window), "xy");
    }

    #[test]
    fn a_long_text_scrolls() {
        let long: String = (0..100).map(|at| format!("line {at}\n")).collect();
        let mut window = shown(&long, &["Copy"], USUAL);
        // The lines that are at least partly in view.
        let texts = |window: &Window| -> Vec<String> {
            let texts = window.drawing().into_iter().filter_map(|command| match command.shape {
                Shape::Text { text, .. } if text.starts_with("line") => Some(text),
                _ => None,
            });
            texts.collect()
        };
        assert_eq!(texts(&window)[0], "line 0");
        let page = texts(&window).len();
        assert!((10..40).contains(&page), "{page} lines are drawn");
        assert_eq!(window.hear(&Heard::Wheeled(1.0), true), (false, None));
        assert_eq!(window.hear(&Heard::Wheeled(-1.0), true), (true, None));
        assert_eq!(texts(&window)[0], "line 3");
        assert_eq!(key(&mut window, "End"), (true, None));
        assert_eq!(texts(&window).last().map(String::as_str), Some("line 99"));
        // Every line in view is whole, at the end as at the start.
        assert_eq!(texts(&window).len(), page);
        assert_eq!(reading(&mut window).view[3], page as f32 * TEXT_LINE);
        assert_eq!(key(&mut window, "PageDown"), (false, None));
        assert_eq!(key(&mut window, "Home"), (true, None));
        // The bar goes where it is dragged, however far.
        let bar = reading(&mut window).bar().unwrap();
        assert_eq!(press(&mut window, bar, true), (true, None));
        let (x, y) = (bar[0] + 3.0, bar[1] + bar[3] / 2.0);
        assert_eq!(window.hear(&Heard::Moved { x, y: y + 900.0, held: true }, false), (true, None));
        assert_eq!(texts(&window).last().map(String::as_str), Some("line 99"));
        window.hear(&Heard::Released, false);
        assert_eq!(window.hear(&Heard::Moved { x, y, held: false }, false).1, None);
        assert_eq!(texts(&window).last().map(String::as_str), Some("line 99"));
        // Made smaller, it shows from the line that was at the top.
        window.hear(&Heard::Wheeled(5.0), false);
        let top = texts(&window)[0].clone();
        assert!(window.fit(SMALL));
        assert_eq!(texts(&window)[0], top);
        // A short text has nothing to scroll.
        let mut short = shown("line", &[], USUAL);
        assert!(reading(&mut short).bar().is_none());
        assert_eq!(short.hear(&Heard::Wheeled(-1.0), false), (false, None));
    }

    #[test]
    fn text_is_selected_and_copied() {
        let mut window = shown("one **two** three\nfour", &[], USUAL);
        let [left, top, ..] = reading(&mut window).view;
        let at = |window: &mut Window, characters: usize| left + reading(window).text.width(0..characters);
        let (from, to) = (at(&mut window, 4), at(&mut window, 7));
        // From its first moment: selecting answers nothing.
        assert_eq!(window.hear(&Heard::Pressed { x: from, y: top + 5.0, shift: false }, true), (true, None));
        assert_eq!(window.hear(&Heard::Moved { x: to, y: top + 5.0, held: true }, true), (true, None));
        window.hear(&Heard::Released, true);
        assert_eq!(reading(&mut window).copied(), "two");
        // On to the next line, and past the end.
        window.hear(&Heard::Pressed { x: from, y: top + 15.0, shift: false }, false);
        window.hear(&Heard::Moved { x: left + 300.0, y: top + TEXT_LINE + 5.0, held: true }, false);
        window.hear(&Heard::Released, false);
        assert_eq!(reading(&mut window).copied(), "two three\nfour");
        // Twice for a word, and once more for its line.
        let x = at(&mut window, 9);
        let again = Heard::Pressed { x, y: top + 5.0, shift: false };
        window.hear(&again, false);
        assert!(reading(&mut window).selection().is_empty());
        window.hear(&again, false);
        assert_eq!(reading(&mut window).copied(), "three");
        window.hear(&again, false);
        assert_eq!(reading(&mut window).copied(), "one two three");
        // With nothing selected, all of it, which is then seen selected.
        window.hear(&Heard::Pressed { x: left + 300.0, y: top + 5.0, shift: false }, false);
        assert_eq!(reading(&mut window).copied(), "one two three\nfour");
        assert_eq!(reading(&mut window).selection(), 0..18);
    }

    #[test]
    fn a_selection_held_past_the_edge_scrolls_on() {
        let mut window = shown(&"line\n".repeat(100), &[], USUAL);
        let [left, top, _, height] = reading(&mut window).view;
        window.hear(&Heard::Pressed { x: left, y: top + 5.0, shift: false }, false);
        assert!(!window.tick());
        window.hear(&Heard::Moved { x: left, y: top + height + 40.0, held: true }, false);
        let scrolled = reading(&mut window).scroll;
        assert!(scrolled > 0.0 && window.tick() && reading(&mut window).scroll > scrolled);
        window.hear(&Heard::Released, false);
        assert!(!window.tick());
    }
}
