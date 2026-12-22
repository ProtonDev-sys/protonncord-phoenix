//! What the host's own dialogs over Phoenix's window share: the look of
//! Discord's, with the window dimmed behind the card, the row of buttons,
//! what the user did as a dialog hears it, and the loop that shows one and
//! waits for its answer.
//!
//! There are two kinds: the host's question (`ask.rs`) and a plugin's
//! window (`plugin_window.rs`). The host shows one at a time, the question
//! before any window and the window opened last before the others, and no
//! surface of a plugin's while one shows.
//!
//! What is clicked in a dialog's first moment is left out: a second click
//! on what opened it must not land on one of its buttons.

use super::{
    Colour, Command, Font, Input, Placement, Shape,
    measure::{self, TextStyle},
};
use protoncord_phoenix_api::{
    OVERLAY_EVENT_CLICK, OVERLAY_EVENT_KEY, OVERLAY_EVENT_LEAVE, OVERLAY_EVENT_MOVE, OVERLAY_EVENT_TEXT, OVERLAY_EVENT_WHEEL,
};
use std::{
    sync::{
        Arc,
        mpsc::{RecvTimeoutError, channel},
    },
    time::{Duration, Instant},
};

/// How long a dialog shows before it takes an answer.
const DEAF: Duration = Duration::from_millis(500);
/// How long the button pressed is seen pressed.
const PRESSED: Duration = Duration::from_millis(120);
/// How often the window's size and whoever asked are looked at.
pub(super) const TICK: Duration = Duration::from_millis(60);

/// Phoenix's title bar, which stays in reach: the window can be moved,
/// minimised and closed with a dialog in it.
const TITLE_BAR: f32 = 32.0;
/// How wide a dialog is, as Discord's small ones are.
pub(super) const WIDTH: f32 = 440.0;
pub(super) const PADDING: f32 = 24.0;
/// Room around the card for its shadow. The card's top left corner is this
/// far into its surface.
pub(super) const MARGIN: f32 = 24.0;

const SCRIM: &str = "Backdrop";
const SCRIM_TOP: &str = "Backdrop, title bar";

pub(super) const HEADING_LINE: f32 = 26.0;
pub(super) const HEADING: TextStyle = TextStyle { font: Font::Text, size: 20.0, weight: 700, italic: false };
pub(super) const TEXT_LINE: f32 = 20.0;
pub(super) const TEXT: TextStyle = TextStyle { font: Font::Text, size: 14.0, weight: 400, italic: false };
const LABEL: TextStyle = TextStyle { font: Font::Text, size: 14.0, weight: 600, italic: false };

/// The theme's colours, as the dialogs use them.
#[derive(Clone, Copy)]
pub(super) struct Look {
    pub(super) card: Colour,
    pub(super) edge: Colour,
    pub(super) strong: Colour,
    pub(super) text: Colour,
    pub(super) muted: Colour,
    /// Behind what is listed, and behind each thing listed.
    pub(super) panel: Colour,
    pub(super) pill: Colour,
    /// The secondary button: at rest, lit, its words.
    secondary: [Colour; 3],
    /// The primary button: at rest, lit, pressed, its words.
    primary: [Colour; 4],
    focus: Colour,
    /// A text field, and its edge while it has the keyboard and not.
    pub(super) field: Colour,
    pub(super) field_edge: [Colour; 2],
    /// Behind selected text.
    pub(super) selection: Colour,
}

fn colour_of(rgba: u32) -> Colour {
    rgba.to_be_bytes().map(|channel| f32::from(channel) / 255.0)
}

pub(super) fn faded(colour: Colour, alpha: f32) -> Colour {
    [colour[0], colour[1], colour[2], alpha]
}

impl Look {
    pub(super) fn now() -> Self {
        let token = |name: &str, fallback: u32| colour_of(crate::settings::colour(name).unwrap_or(fallback));
        // Solid, whatever alpha the theme gives it.
        let solid = |name: &str, fallback: u32| faded(token(name, fallback), 1.0);
        let text = solid("text-default", 0xdfe0_e2ff);
        let accent = solid("background-brand", 0x5865_f2ff);
        Self {
            card: solid("background-surface-high", 0x2c2d_32ff),
            edge: token("border-subtle", 0x9797_9f1f),
            strong: solid("text-strong", 0xfbfb_fbff),
            text,
            muted: solid("text-muted", 0x9495_9cff),
            panel: faded(text, 0.05),
            pill: faded(text, 0.10),
            secondary: [
                token("control-secondary-background-default", 0x9797_9f1f),
                token("control-secondary-background-hover", 0x9797_9f33),
                solid("control-secondary-text-default", 0xebeb_edff),
            ],
            primary: [
                token("control-primary-background-default", 0x5865_f2ff),
                token("control-primary-background-hover", 0x4752_c4ff),
                token("control-primary-background-active", 0x3c45_a5ff),
                solid("control-primary-text-default", 0xffff_ffff),
            ],
            focus: solid("border-focus", 0x5197_edff),
            field: token("input-background-default", 0x0000_001f),
            field_edge: [accent, token("input-border-default", 0xffff_ff0d)],
            selection: faded(accent, 0.45),
        }
    }
}

pub(super) fn block(area: [f32; 4], radius: f32, fill: Colour) -> Command {
    Command { shape: Shape::Rect { area, radius }, fill: Some(fill), stroke: None, width: 1.0, opacity: 1.0, rotate: 0.0 }
}

pub(super) fn outline(area: [f32; 4], radius: f32, stroke: Colour, width: f32) -> Command {
    Command { shape: Shape::Rect { area, radius }, fill: None, stroke: Some(stroke), width, opacity: 1.0, rotate: 0.0 }
}

pub(super) fn line(from: [f32; 2], to: [f32; 2], stroke: Colour, width: f32) -> Command {
    Command { shape: Shape::Line { from, to }, fill: None, stroke: Some(stroke), width, opacity: 1.0, rotate: 0.0 }
}

/// `text` on one line of `area`, at its left or, with `align` 1, its middle.
pub(super) fn words(text: &str, area: [f32; 4], style: TextStyle, align: u8, fill: Colour) -> Command {
    let TextStyle { font, size, weight, italic } = style;
    let shape = Shape::Text { text: text.to_owned(), area, size, weight, italic, align, valign: 1, wrap: false, font };
    Command { shape, fill: Some(fill), stroke: None, width: 1.0, opacity: 1.0, rotate: 0.0 }
}

pub(super) fn inside([left, top, width, height]: [f32; 4], x: f32, y: f32) -> bool {
    (left..left + width).contains(&x) && (top..top + height).contains(&y)
}

/// A card this large, as its surface draws it: its shadow, and the card.
pub(super) fn card((width, height): (f32, f32), look: &Look) -> Vec<Command> {
    // The shadow, as under Discord's menus: layers each a little wider and
    // fainter, lower than the card.
    const LAYERS: usize = 8;
    let mut drawn: Vec<Command> = (1..=LAYERS)
        .map(|step| {
            let spread = step as f32 * (MARGIN - 6.0) / LAYERS as f32;
            let area = [MARGIN - spread, MARGIN - spread + 6.0, width + spread * 2.0, height + spread * 2.0 - 6.0];
            block(area, 12.0 + spread, [0.0, 0.0, 0.0, 0.045])
        })
        .collect();
    drawn.push(block([MARGIN, MARGIN, width, height], 12.0, look.card));
    drawn.push(outline([MARGIN + 0.5, MARGIN + 0.5, width - 1.0, height - 1.0], 11.5, look.edge, 1.0));
    drawn
}

/// Whether a point of the surface is on its card.
pub(super) fn on_card((width, height): (f32, f32), x: f32, y: f32) -> bool {
    inside([MARGIN, MARGIN, width, height], x, y)
}

/// A dialog's buttons, in the order the keyboard goes through them: the one
/// under the mouse, the one the keyboard is on and the one pressed, by
/// their places.
pub(super) struct Buttons {
    /// Each one's label, and whether it is the dialog's main one.
    list: Vec<(String, bool)>,
    pub(super) areas: Vec<[f32; 4]>,
    pub(super) lit: Option<usize>,
    pub(super) focused: Option<usize>,
    pub(super) pressed: Option<usize>,
}

impl Buttons {
    const HEIGHT: f32 = 38.0;
    const GAP: f32 = 8.0;

    pub(super) fn new(list: Vec<(String, bool)>) -> Self {
        Self { list, areas: Vec::new(), lit: None, focused: None, pressed: None }
    }

    fn widths(&self) -> Vec<f32> {
        let wide = |label: &str| measure::drawn(label, LABEL).last().copied().unwrap_or(0.0);
        self.list.iter().map(|(label, _)| (wide(label) + 32.0).max(96.0).ceil()).collect()
    }

    /// Whether the buttons fit on one row of `room`.
    pub(super) fn fit(&self, room: f32) -> bool {
        self.widths().iter().map(|wide| wide + Self::GAP).sum::<f32>() - Self::GAP <= room
    }

    /// Puts the buttons at `left` and `down` in `room`, and says how tall
    /// they are: on one row, the last at the right, or where they do not fit
    /// on as few rows as will do, which they fill.
    pub(super) fn place(&mut self, left: f32, down: f32, room: f32) -> f32 {
        let widths = self.widths();
        if self.fit(room) {
            let mut right = left + room;
            self.areas = vec![[0.0; 4]; widths.len()];
            for (area, wide) in self.areas.iter_mut().zip(&widths).rev() {
                *area = [right - wide, down, *wide, Self::HEIGHT];
                right -= wide + Self::GAP;
            }
            return Self::HEIGHT;
        }
        let across = |row: &[f32]| row.iter().map(|wide| wide + Self::GAP).sum::<f32>() - Self::GAP;
        let mut rows: Vec<Vec<f32>> = Vec::new();
        for wide in widths.iter().map(|wide| wide.min(room)) {
            match rows.last_mut() {
                Some(row) if across(row) + Self::GAP + wide <= room => row.push(wide),
                _ => rows.push(vec![wide]),
            }
        }
        // As many on each row, all as wide, where the labels let them be.
        let columns = widths.len().div_ceil(rows.len());
        let even = (room - (columns - 1) as f32 * Self::GAP) / columns as f32;
        if widths.iter().all(|wide| *wide <= even) {
            rows = widths.chunks(columns).map(|row| vec![even; row.len()]).collect();
        }
        self.areas.clear();
        for (at, row) in rows.iter().enumerate() {
            let more = (room - across(row)) / row.len() as f32;
            let mut from = left;
            for wide in row {
                self.areas.push([from, down + at as f32 * (Self::HEIGHT + Self::GAP), wide + more, Self::HEIGHT]);
                from += wide + more + Self::GAP;
            }
        }
        rows.len() as f32 * (Self::HEIGHT + Self::GAP) - Self::GAP
    }

    pub(super) fn draw(&self, look: &Look, drawn: &mut Vec<Command>) {
        for (at, ((label, main), area)) in self.list.iter().zip(&self.areas).enumerate() {
            let (lit, pressed) = (self.lit == Some(at), self.pressed == Some(at));
            let (fill, text) = match main {
                false => (look.secondary[usize::from(lit || pressed)], look.secondary[2]),
                true if pressed => (look.primary[2], look.primary[3]),
                true => (look.primary[usize::from(lit)], look.primary[3]),
            };
            drawn.push(block(*area, 8.0, fill));
            if self.focused == Some(at) {
                let around = [area[0] - 3.0, area[1] - 3.0, area[2] + 6.0, area[3] + 6.0];
                drawn.push(outline(around, 11.0, look.focus, 2.0));
            }
            drawn.push(words(label, *area, LABEL, 1, text));
        }
    }

    pub(super) fn at(&self, x: f32, y: f32) -> Option<usize> {
        self.areas.iter().position(|area| inside(*area, x, y))
    }

    /// Lights the button under the mouse. Whether that is another one.
    pub(super) fn light(&mut self, lit: Option<usize>) -> bool {
        std::mem::replace(&mut self.lit, lit) != lit
    }

    /// Presses the button at `at`, if there is one.
    pub(super) fn press(&mut self, at: Option<usize>) -> (bool, Option<usize>) {
        self.pressed = at;
        (at.is_some(), at)
    }

    /// Tab and the arrows go between the buttons, and with `field` Tab goes
    /// past them to it; Enter and Space press the one the keyboard is on.
    /// Whether the buttons changed, and the one pressed.
    pub(super) fn key(&mut self, key: &str, shift: bool, field: bool) -> (bool, Option<usize>) {
        let last = self.list.len().saturating_sub(1);
        match key {
            "Tab" | "Left" | "Right" => {
                let tab = key == "Tab";
                let back = key == "Left" || (tab && shift);
                let past = tab && field;
                self.focused = match (self.focused, back) {
                    (Some(0), true) | (None, true) if self.focused.is_none() || !past => Some(last),
                    (Some(at), false) if at == last => (!past).then_some(0),
                    (Some(0), true) => None,
                    (Some(at), true) => Some(at - 1),
                    (Some(at), false) => Some(at + 1),
                    (None, _) => Some(0),
                };
                (true, None)
            }
            "Enter" | "Space" => self.press(self.focused),
            _ => (false, None),
        }
    }
}

/// What the user did with a dialog, at points of its surface.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Heard {
    /// The mouse is here, with its button still down after a press or not.
    Moved { x: f32, y: f32, held: bool },
    /// The mouse left the card.
    Left,
    Pressed { x: f32, y: f32, shift: bool },
    Released,
    /// The wheel turned by this much of a notch: up, or down when negative.
    Wheeled(f32),
    Key { key: String, control: bool, shift: bool, alt: bool },
    Typed(String),
    /// The dimmed window was clicked, beside the card.
    Beside,
}

impl Heard {
    /// The event of `kind` a surface called `name` told of.
    pub(super) fn read(kind: u32, name: &str, json: &str) -> Option<Self> {
        let said: serde_json::Value = serde_json::from_str(json).ok()?;
        let number = |key: &str| said[key].as_f64().map(|number| number as f32);
        let held = |key: &str| said[key] == true;
        if name == SCRIM {
            return (kind == OVERLAY_EVENT_CLICK && said["button"] == "left").then_some(Self::Beside);
        }
        Some(match kind {
            OVERLAY_EVENT_MOVE => Self::Moved { x: number("x")?, y: number("y")?, held: held("held") },
            OVERLAY_EVENT_LEAVE => Self::Left,
            OVERLAY_EVENT_CLICK if said["button"] == "left" => {
                Self::Pressed { x: number("x")?, y: number("y")?, shift: held("shift") }
            }
            super::EVENT_RELEASED => Self::Released,
            OVERLAY_EVENT_WHEEL => Self::Wheeled(number("delta")? / 120.0),
            OVERLAY_EVENT_KEY => {
                let key = said["key"].as_str()?.to_owned();
                Self::Key { key, control: held("ctrl"), shift: held("shift"), alt: held("alt") }
            }
            OVERLAY_EVENT_TEXT => Self::Typed(said["text"].as_str()?.to_owned()),
            _ => return None,
        })
    }
}

/// How a dialog ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended<Answer> {
    Answered(Answer),
    /// Whoever asked no longer wants it.
    Unwanted,
}

/// A dialog of the host's own.
pub(super) trait Dialog {
    type Answer;

    /// Lays the card out for a window with room for one as large as `most`.
    /// `false` when it does not fit, and is as it was.
    fn fit(&mut self, most: (f32, f32)) -> bool;

    /// How large the card is.
    fn size(&self) -> (f32, f32);

    fn drawing(&self) -> Vec<Command>;

    /// Something the user did: whether the dialog changed, and the answer,
    /// if it was one. None is given while it is `deaf`.
    fn hear(&mut self, heard: &Heard, deaf: bool) -> (bool, Option<Self::Answer>);

    /// Whether a button is seen pressed.
    fn pressed(&self) -> bool;

    /// A moment passed. Whether the dialog changed.
    fn tick(&mut self) -> bool {
        false
    }

    /// The mouse's pointer where it is now, and the foot of the caret, where
    /// text is typed.
    fn hints(&self) -> (super::Pointer, Option<(f32, f32)>);
}

/// Phoenix's window's inside in logical pixels, while it can show a dialog.
fn room() -> Option<(f32, f32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    let phoenix = crate::window::handle();
    if phoenix.is_null() {
        return None;
    }
    // SAFETY: plain queries of Phoenix's window.
    if unsafe { IsWindowVisible(phoenix) == 0 || IsIconic(phoenix) != 0 } {
        return None;
    }
    let (_, (width, height), scale) = super::client_area(phoenix)?;
    Some((width as f32 / scale, height as f32 / scale))
}

/// The largest card a window with this `room` has a place for.
fn most((width, height): (f32, f32)) -> (f32, f32) {
    (width - 2.0 * MARGIN, height - TITLE_BAR - 2.0 * MARGIN)
}

/// Whether this is the thread Phoenix's window belongs to, which cannot wait
/// here: nothing would be drawn, nor any click taken, meanwhile.
fn on_phoenix_thread() -> bool {
    use windows_sys::Win32::{System::Threading::GetCurrentThreadId, UI::WindowsAndMessaging::GetWindowThreadProcessId};
    // SAFETY: plain queries.
    unsafe { GetWindowThreadProcessId(crate::window::handle(), std::ptr::null_mut()) == GetCurrentThreadId() }
}

/// Puts a dialog's surfaces where they belong in a window with `room`.
fn place(owner: u64, name: &str, (width, height): (f32, f32), room: (f32, f32)) {
    let whole = Placement { cursor: false, at: (0.0, 0.0), x: 0.0, y: 0.0, width: 0.0, height: 0.0, input: Input::None };
    let below = (room.1 - TITLE_BAR).max(1.0);
    super::put(owner, SCRIM_TOP, Placement { height: TITLE_BAR, ..whole });
    super::put(owner, SCRIM, Placement { y: TITLE_BAR, height: below, input: Input::Clicks, ..whole });
    super::put(owner, name, Placement {
        at: (0.5, 0.5),
        y: TITLE_BAR / 2.0,
        width: width + 2.0 * MARGIN,
        height: height + 2.0 * MARGIN,
        input: Input::Keyboard,
        ..whole
    });
}

/// Shows `dialog` over Phoenix's window, as `owner`'s, and waits for it to
/// end; its card's surface is called `name`. `active` is asked `every` so
/// often whether it is still wanted. `None` when there is no window to show
/// it in, or it is too small.
pub(super) fn run<D: Dialog>(
    owner: u64,
    name: &str,
    dialog: &mut D,
    every: Duration,
    active: &dyn Fn() -> bool,
) -> Option<Ended<D::Answer>> {
    if on_phoenix_thread() {
        return None;
    }
    let mut fits = room()?;
    if !dialog.fit(most(fits)) {
        return None;
    }
    let (sender, heard) = channel::<Heard>();
    let handler = move |kind: u32, name: &str, json: &str| {
        if let Some(heard) = Heard::read(kind, name, json) {
            let _ = sender.send(heard);
        }
    };
    super::set_handler(owner, Some(Arc::new(handler)));
    let dim = |height: f32| vec![block([0.0, 0.0, 10_000.0, height], 0.0, [0.0, 0.0, 0.0, 0.7])];
    let draw = |dialog: &D| {
        super::put_drawing(owner, name, dialog.drawing());
        let (pointer, caret) = dialog.hints();
        super::put_hints(owner, name, pointer, caret);
    };
    place(owner, name, dialog.size(), fits);
    super::put_drawing(owner, SCRIM_TOP, dim(TITLE_BAR));
    super::put_drawing(owner, SCRIM, dim(10_000.0));
    draw(dialog);
    let mut seen = Instant::now();
    let mut asked = Instant::now();
    let ended = loop {
        let heard = match heard.recv_timeout(TICK) {
            Ok(heard) => Some(heard),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break Ended::Unwanted,
        };
        // Its first moment starts again once what was over it is gone.
        if super::covered(owner) {
            seen = Instant::now();
        }
        let (changed, answer) = match heard {
            Some(heard) => dialog.hear(&heard, seen.elapsed() < DEAF),
            None => (dialog.tick(), None),
        };
        if changed {
            draw(dialog);
        }
        if let Some(answer) = answer {
            if dialog.pressed() {
                std::thread::sleep(PRESSED);
            }
            break Ended::Answered(answer);
        }
        if asked.elapsed() >= every {
            asked = Instant::now();
            if !active() {
                break Ended::Unwanted;
            }
        }
        // The window may be made another size, or the display's scale change.
        if let Some(now) = room().filter(|now| *now != fits) {
            fits = now;
            if dialog.fit(most(fits)) {
                draw(dialog);
            }
            place(owner, name, dialog.size(), fits);
        }
    };
    super::revoke(owner);
    if !super::showing() {
        measure::forget();
    }
    Some(ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buttons(labels: &[&str]) -> Buttons {
        Buttons::new(labels.iter().map(|label| ((*label).to_owned(), false)).collect())
    }

    #[test]
    fn buttons_are_on_a_row_or_in_columns() {
        let apart = |areas: &[[f32; 4]], room: f32| {
            for (at, area) in areas.iter().enumerate() {
                assert!(area[0] >= 10.0 - 0.5 && area[0] + area[2] <= 10.0 + room + 0.5, "{areas:?}");
                for other in &areas[at + 1..] {
                    let beside = area[0] + area[2] <= other[0] || other[0] + other[2] <= area[0];
                    assert!(beside || area[1] + area[3] <= other[1], "{areas:?}");
                }
            }
        };
        let mut few = buttons(&["Older", "Newer"]);
        assert_eq!(few.place(10.0, 5.0, 392.0), Buttons::HEIGHT);
        apart(&few.areas, 392.0);
        // The last is at the right.
        assert_eq!(few.areas[1][0] + few.areas[1][2], 402.0);
        // Four are two and two, all as wide.
        let mut several = buttons(&["Time", "Date", "Date and time", "Relative"]);
        assert_eq!(several.place(10.0, 5.0, 392.0), 2.0 * Buttons::HEIGHT + Buttons::GAP);
        apart(&several.areas, 392.0);
        assert!(several.areas.iter().all(|area| area[2] == 192.0), "{:?}", several.areas);
        // One left over has its row to itself.
        let mut odd = buttons(&["1", "2", "3", "4", "5"]);
        assert_eq!(odd.place(10.0, 5.0, 300.0), 3.0 * Buttons::HEIGHT + 2.0 * Buttons::GAP);
        apart(&odd.areas, 300.0);
        assert_eq!(odd.areas[4][2], 300.0);
        // Beside a long label, each is as wide as it can be.
        let mut long = buttons(&["Time", "Date", "Date and time", "A label about as long as a label may be."]);
        assert_eq!(long.place(10.0, 5.0, 392.0), 2.0 * Buttons::HEIGHT + Buttons::GAP);
        apart(&long.areas, 392.0);
        let mut narrow = buttons(&["A label about as long as a label may be.", "Short"]);
        assert_eq!(narrow.place(10.0, 5.0, 200.0), 2.0 * Buttons::HEIGHT + Buttons::GAP);
        apart(&narrow.areas, 200.0);
    }

    #[test]
    fn the_keyboard_goes_round_the_buttons() {
        let mut three = buttons(&["1", "2", "3"]);
        let mut go = |key: &str, shift: bool, field: bool| {
            three.key(key, shift, field);
            three.focused
        };
        assert_eq!(go("Tab", false, false), Some(0));
        assert_eq!(go("Right", false, false), Some(1));
        assert_eq!(go("Tab", false, false), Some(2));
        assert_eq!(go("Tab", false, false), Some(0));
        assert_eq!(go("Tab", true, false), Some(2));
        assert_eq!(go("Left", false, false), Some(1));
        // With a field, Tab goes through it as well; the arrows do not.
        assert_eq!(go("Tab", false, true), Some(2));
        assert_eq!(go("Right", false, true), Some(0));
        assert_eq!(go("Tab", true, true), None);
        assert_eq!(go("Tab", true, true), Some(2));
        assert_eq!(go("Tab", false, true), None);
        assert_eq!(go("Tab", false, true), Some(0));
        assert_eq!(three.key("Enter", false, true), (true, Some(0)));
    }

    #[test]
    fn what_is_heard_is_read_from_a_surface() {
        let heard = |kind, json| Heard::read(kind, "Window", json);
        assert_eq!(
            heard(OVERLAY_EVENT_CLICK, r#"{"x":4,"y":5.5,"button":"left","shift":true}"#),
            Some(Heard::Pressed { x: 4.0, y: 5.5, shift: true })
        );
        assert_eq!(heard(OVERLAY_EVENT_CLICK, r#"{"x":4,"y":5,"button":"right"}"#), None);
        assert_eq!(heard(OVERLAY_EVENT_WHEEL, r#"{"x":4,"y":5,"delta":-240}"#), Some(Heard::Wheeled(-2.0)));
        assert_eq!(heard(OVERLAY_EVENT_MOVE, r#"{"x":4,"y":5}"#), Some(Heard::Moved { x: 4.0, y: 5.0, held: false }));
        // Beside the card, only a left click means anything.
        assert_eq!(Heard::read(OVERLAY_EVENT_CLICK, SCRIM, r#"{"x":4,"y":5,"button":"left"}"#), Some(Heard::Beside));
        assert_eq!(Heard::read(OVERLAY_EVENT_MOVE, SCRIM, r#"{"x":4,"y":5}"#), None);
        assert_eq!(Heard::read(OVERLAY_EVENT_LEAVE, SCRIM, "{}"), None);
    }
}
