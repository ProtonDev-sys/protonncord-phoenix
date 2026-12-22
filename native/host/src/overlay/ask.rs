//! A question over Phoenix's window: may this plugin do more? Drawn as one
//! of Discord's own dialogs, in its font and the theme's colours, with the
//! window dimmed behind it.
//!
//! Only the host asks here, and nothing a plugin does can answer or cover
//! it: a plugin's surfaces are out of the way while it shows, what is
//! clicked or typed in its first moment is left out (a second click on
//! what asked must not land on Allow), and nothing is chosen until the
//! user moves to it. Escape, or a click beside it, is a no.

use super::{Colour, Command, Font, Input, Placement, Shape};
use protoncord_phoenix_api::{OVERLAY_EVENT_CLICK, OVERLAY_EVENT_KEY, OVERLAY_EVENT_LEAVE, OVERLAY_EVENT_MOVE};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{RecvTimeoutError, channel},
    },
    time::{Duration, Instant},
};

/// The host's own surfaces, among the plugins'.
pub(super) const HOST: u64 = u64::MAX;

/// What is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Question {
    /// The question itself: the dialog's heading.
    pub(crate) title: String,
    /// Why, in the plugin's words.
    pub(crate) reason: String,
    /// What saying yes allows: each kind, and what of it.
    pub(crate) groups: Vec<(&'static str, Vec<String>)>,
    /// What can be done about it later.
    pub(crate) note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Allowed,
    Refused,
}

/// How long the dialog shows before it takes an answer.
const DEAF: Duration = Duration::from_millis(500);
/// How long the button pressed is seen pressed.
const PRESSED: Duration = Duration::from_millis(120);
/// How often the window's size and the plugin are looked at.
const TICK: Duration = Duration::from_millis(60);

/// Phoenix's title bar, which stays in reach: the window can be moved,
/// minimised and closed with a question in it.
const TITLE_BAR: f32 = 32.0;
const WIDTH: f32 = 440.0;
const PADDING: f32 = 24.0;
/// Room around the card for its shadow.
const MARGIN: f32 = 24.0;
/// The least of Phoenix's window the dialog fits in.
const LEAST: (f32, f32) = (WIDTH + 2.0 * MARGIN, 300.0);

const SCRIM: &str = "Question backdrop";
const SCRIM_TOP: &str = "Question backdrop, title bar";

/// The dialog's two buttons, in the order the keyboard goes through them.
const BUTTONS: [(&str, Answer); 2] = [("Don't allow", Answer::Refused), ("Allow", Answer::Allowed)];

/// The theme's colours, as the dialog uses them.
#[derive(Clone, Copy)]
struct Look {
    card: Colour,
    edge: Colour,
    strong: Colour,
    text: Colour,
    muted: Colour,
    /// Behind what is listed, and behind each thing listed.
    panel: Colour,
    pill: Colour,
    /// The secondary button: at rest, lit, its words.
    secondary: [Colour; 3],
    /// The primary button: at rest, lit, pressed, its words.
    primary: [Colour; 4],
    focus: Colour,
}

fn colour_of(rgba: u32) -> Colour {
    rgba.to_be_bytes().map(|channel| f32::from(channel) / 255.0)
}

fn faded(colour: Colour, alpha: f32) -> Colour {
    [colour[0], colour[1], colour[2], alpha]
}

impl Look {
    fn now() -> Self {
        let token = |name: &str, fallback: u32| colour_of(crate::settings::colour(name).unwrap_or(fallback));
        // Solid, whatever alpha the theme gives it.
        let solid = |name: &str, fallback: u32| faded(token(name, fallback), 1.0);
        let text = solid("text-default", 0xdfe0_e2ff);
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
        }
    }
}

/// How wide `text` is, `size` pixels tall.
fn width_of(text: &str, size: f32, bold: bool) -> f32 {
    let wide = super::text_edges(text).and_then(|edges| edges.last().copied()).unwrap_or(text.chars().count() as f32 * 8.4);
    // Measured at 16 pixels and a medium weight; a bold line is wider.
    wide * size / 16.0 * if bold { 1.07 } else { 1.01 }
}

/// `text` on lines of at most `width`, broken between words, and inside
/// one only where it is wider than a line by itself.
fn wrapped(text: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
        if measure(&longer) <= width {
            line = longer;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        for character in word.chars() {
            line.push(character);
            if measure(&line) > width && line.chars().count() > 1 {
                line.pop();
                lines.push(std::mem::replace(&mut line, character.to_string()));
            }
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The card as it is laid out: where its buttons are, and everything but
/// them, drawn.
struct Card {
    height: f32,
    buttons: [[f32; 4]; 2],
    drawn: Vec<Command>,
}

fn block(area: [f32; 4], radius: f32, fill: Colour) -> Command {
    Command { shape: Shape::Rect { area, radius }, fill: Some(fill), stroke: None, width: 1.0, opacity: 1.0, rotate: 0.0 }
}

fn outline(area: [f32; 4], radius: f32, stroke: Colour, width: f32) -> Command {
    Command { shape: Shape::Rect { area, radius }, fill: None, stroke: Some(stroke), width, opacity: 1.0, rotate: 0.0 }
}

fn words(text: &str, area: [f32; 4], size: f32, weight: u32, align: u8, font: Font, fill: Colour) -> Command {
    let shape = Shape::Text { text: text.to_owned(), area, size, weight, align, valign: 1, wrap: false, font };
    Command { shape, fill: Some(fill), stroke: None, width: 1.0, opacity: 1.0, rotate: 0.0 }
}

/// Lays `question` out on a card whose top left corner is at `MARGIN`.
fn lay_out(question: &Question, look: &Look) -> Card {
    const HEADING: f32 = 20.0;
    const HEADING_LINE: f32 = 26.0;
    const TEXT: f32 = 14.0;
    const TEXT_LINE: f32 = 20.0;
    const SMALL: f32 = 12.0;
    const SMALL_LINE: f32 = 16.0;
    const PILL: f32 = 24.0;
    const PILL_GAP: f32 = 6.0;
    const BUTTON: f32 = 38.0;
    /// The most one character of a font for code takes, 13 pixels tall.
    const CODE: f32 = 7.8;
    let left = MARGIN + PADDING;
    let room = WIDTH - 2.0 * PADDING;
    let mut down = MARGIN + PADDING;
    let mut over = Vec::new();
    for line in wrapped(&question.title, room, &|text| width_of(text, HEADING, true)) {
        over.push(words(&line, [left, down, room, HEADING_LINE], HEADING, 700, 0, Font::Text, look.strong));
        down += HEADING_LINE;
    }
    if !question.reason.is_empty() {
        down += 6.0;
        let said = format!("\u{201c}{}\u{201d}", question.reason);
        for line in wrapped(&said, room, &|text| width_of(text, TEXT, false)) {
            over.push(words(&line, [left, down, room, TEXT_LINE], TEXT, 400, 0, Font::Text, look.text));
            down += TEXT_LINE;
        }
    }
    for (heading, listed) in &question.groups {
        down += 16.0;
        let top = down;
        let inside = left + 12.0;
        let within = room - 24.0;
        down += 10.0;
        let mut rows = vec![words(heading, [inside, down, within, SMALL_LINE], SMALL, 600, 0, Font::Text, look.muted)];
        down += SMALL_LINE + 8.0;
        let mut across = 0.0;
        for name in listed {
            let wide = (name.chars().count() as f32 * CODE + 16.0).min(within);
            if across > 0.0 && across + wide > within {
                across = 0.0;
                down += PILL + PILL_GAP;
            }
            rows.push(block([inside + across, down, wide, PILL], 6.0, look.pill));
            rows.push(words(name, [inside + across + 8.0, down, wide - 8.0, PILL], 13.0, 400, 0, Font::Code, look.strong));
            across += wide + PILL_GAP;
        }
        down += PILL + 12.0;
        over.push(block([left, top, room, down - top], 8.0, look.panel));
        over.extend(rows);
    }
    if !question.note.is_empty() {
        down += 12.0;
        for line in wrapped(&question.note, room, &|text| width_of(text, SMALL, false)) {
            over.push(words(&line, [left, down, room, SMALL_LINE], SMALL, 400, 0, Font::Text, look.muted));
            down += SMALL_LINE;
        }
    }
    down += 20.0;
    let mut right = left + room;
    let mut buttons = [[0.0; 4]; 2];
    for (at, (label, _)) in BUTTONS.iter().enumerate().rev() {
        let wide = (width_of(label, TEXT, true) + 32.0).max(96.0).ceil();
        buttons[at] = [right - wide, down, wide, BUTTON];
        right -= wide + 8.0;
    }
    down += BUTTON + PADDING;
    let height = (down - MARGIN).ceil();
    // The shadow, as under Discord's menus: layers each a little wider and
    // fainter, lower than the card.
    const LAYERS: usize = 8;
    let mut drawn: Vec<Command> = (1..=LAYERS)
        .map(|step| {
            let spread = step as f32 * (MARGIN - 6.0) / LAYERS as f32;
            let area = [MARGIN - spread, MARGIN - spread + 6.0, WIDTH + spread * 2.0, height + spread * 2.0 - 6.0];
            block(area, 12.0 + spread, [0.0, 0.0, 0.0, 0.045])
        })
        .collect();
    drawn.push(block([MARGIN, MARGIN, WIDTH, height], 12.0, look.card));
    drawn.push(outline([MARGIN + 0.5, MARGIN + 0.5, WIDTH - 1.0, height - 1.0], 11.5, look.edge, 1.0));
    drawn.extend(over);
    Card { height, buttons, drawn }
}

/// The dialog as it stands: the button under the mouse, the one the
/// keyboard is on and the one pressed, by their places in `BUTTONS`.
struct Dialog {
    card: Card,
    look: Look,
    lit: Option<usize>,
    focused: Option<usize>,
    pressed: Option<usize>,
}

impl Dialog {
    fn new(question: &Question, look: Look) -> Self {
        Self { card: lay_out(question, &look), look, lit: None, focused: None, pressed: None }
    }

    fn drawing(&self) -> Vec<Command> {
        let mut drawn = self.card.drawn.clone();
        for (at, (label, answer)) in BUTTONS.iter().enumerate() {
            let area = self.card.buttons[at];
            let (lit, pressed) = (self.lit == Some(at), self.pressed == Some(at));
            let (fill, text) = match answer {
                Answer::Refused => (self.look.secondary[usize::from(lit || pressed)], self.look.secondary[2]),
                Answer::Allowed if pressed => (self.look.primary[2], self.look.primary[3]),
                Answer::Allowed => (self.look.primary[usize::from(lit)], self.look.primary[3]),
            };
            drawn.push(block(area, 8.0, fill));
            if self.focused == Some(at) {
                let around = [area[0] - 3.0, area[1] - 3.0, area[2] + 6.0, area[3] + 6.0];
                drawn.push(outline(around, 11.0, self.look.focus, 2.0));
            }
            drawn.push(words(label, area, 14.0, 600, 1, Font::Text, text));
        }
        drawn
    }

    fn button_at(&self, x: f32, y: f32) -> Option<usize> {
        self.card.buttons.iter().position(|[left, top, width, height]| (*left..left + width).contains(&x) && (*top..top + height).contains(&y))
    }

    /// Whether a point of the card's surface is on the card.
    fn holds(&self, x: f32, y: f32) -> bool {
        (MARGIN..MARGIN + WIDTH).contains(&x) && (MARGIN..MARGIN + self.card.height).contains(&y)
    }

    /// Something the user did on `surface`: whether the dialog changed, and
    /// the answer, if it was one. An answer while it is `deaf` is not taken.
    fn hear(&mut self, kind: u32, surface: &str, json: &str, deaf: bool) -> (bool, Option<Answer>) {
        let said: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        let point = || Some((said["x"].as_f64()? as f32, said["y"].as_f64()? as f32));
        let backdrop = surface == SCRIM;
        match kind {
            OVERLAY_EVENT_MOVE if !backdrop => {
                let lit = point().and_then(|(x, y)| self.button_at(x, y));
                (std::mem::replace(&mut self.lit, lit) != lit, None)
            }
            OVERLAY_EVENT_LEAVE if !backdrop => (self.lit.take().is_some(), None),
            _ if deaf => (false, None),
            OVERLAY_EVENT_CLICK if said["button"] == "left" => {
                let Some((x, y)) = point() else { return (false, None) };
                if backdrop || !self.holds(x, y) {
                    return (false, Some(Answer::Refused));
                }
                self.pressed = self.button_at(x, y);
                (self.pressed.is_some(), self.pressed.map(|at| BUTTONS[at].1))
            }
            OVERLAY_EVENT_KEY => match said["key"].as_str().unwrap_or("") {
                "Escape" => (false, Some(Answer::Refused)),
                "Tab" | "Left" | "Right" => {
                    let back = said["key"] == "Left" || (said["key"] == "Tab" && said["shift"] == true);
                    self.focused = Some(match self.focused {
                        None => usize::from(back),
                        Some(at) => (at + 1) % BUTTONS.len(),
                    });
                    (true, None)
                }
                "Enter" | "Space" => {
                    self.pressed = self.focused;
                    (self.pressed.is_some(), self.pressed.map(|at| BUTTONS[at].1))
                }
                _ => (false, None),
            },
            _ => (false, None),
        }
    }
}

/// Phoenix's window's inside in logical pixels, while it can show the
/// dialog.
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

/// Puts the dialog's surfaces where they belong in a window with `room`.
fn place(name: &str, dialog: &Dialog, (_, height): (f32, f32)) {
    let whole = Placement { cursor: false, at: (0.0, 0.0), x: 0.0, y: 0.0, width: 0.0, height: 0.0, input: Input::None };
    let below = (height - TITLE_BAR).max(1.0);
    super::put(HOST, SCRIM_TOP, Placement { height: TITLE_BAR, ..whole });
    super::put(HOST, SCRIM, Placement { y: TITLE_BAR, height: below, input: Input::Clicks, ..whole });
    super::put(HOST, name, Placement {
        at: (0.5, 0.5),
        y: TITLE_BAR / 2.0,
        width: WIDTH + 2.0 * MARGIN,
        height: dialog.card.height + 2.0 * MARGIN,
        input: Input::Keyboard,
        ..whole
    });
}

/// One question at a time; another waits for its turn.
static ASKING: Mutex<()> = Mutex::new(());

/// Asks the user `question` over Phoenix's window and waits for the answer:
/// a no if `active` stops meanwhile. `None` when there is no window to ask
/// in, or it is too small.
pub(crate) fn ask(question: &Question, active: &dyn Fn() -> bool) -> Option<Answer> {
    let _turn = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut fits = room().filter(|room| room.0 >= LEAST.0 && room.1 >= LEAST.1)?;
    let (sender, heard) = channel::<(u32, String, String)>();
    let handler = move |kind: u32, name: &str, json: &str| {
        let _ = sender.send((kind, name.to_owned(), json.to_owned()));
    };
    super::set_handler(HOST, Some(Arc::new(handler)));
    let mut dialog = Dialog::new(question, Look::now());
    if dialog.card.height + 2.0 * MARGIN > fits.1 - TITLE_BAR {
        super::revoke(HOST);
        return None;
    }
    let name = question.title.as_str();
    let dim = |height: f32| vec![block([0.0, 0.0, 10_000.0, height], 0.0, [0.0, 0.0, 0.0, 0.7])];
    place(name, &dialog, fits);
    super::put_drawing(HOST, SCRIM_TOP, dim(TITLE_BAR));
    super::put_drawing(HOST, SCRIM, dim(10_000.0));
    super::put_drawing(HOST, name, dialog.drawing());
    let shown = Instant::now();
    let answer = loop {
        match heard.recv_timeout(TICK) {
            Ok((kind, surface, json)) => {
                let (changed, answer) = dialog.hear(kind, &surface, &json, shown.elapsed() < DEAF);
                if changed {
                    super::put_drawing(HOST, name, dialog.drawing());
                }
                if let Some(answer) = answer {
                    if dialog.pressed.is_some() {
                        std::thread::sleep(PRESSED);
                    }
                    break answer;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break Answer::Refused,
        }
        if !active() {
            break Answer::Refused;
        }
        // The window may be made another size, or the display's scale change.
        if let Some(now) = room().filter(|now| *now != fits) {
            fits = now;
            place(name, &dialog, fits);
        }
    };
    super::revoke(HOST);
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question() -> Question {
        Question {
            title: "Let TabComplete run 2 programs?".into(),
            reason: "To install yaml-language-server and use it in code blocks".into(),
            groups: vec![("Runs on this PC as you, outside the sandbox", vec!["npm".into(), "node".into()])],
            note: "You can take this back on TabComplete's Permissions page.".into(),
        }
    }

    fn at(dialog: &Dialog, button: usize) -> String {
        let [x, y, width, height] = dialog.card.buttons[button];
        format!(r#"{{"x":{},"y":{},"button":"left"}}"#, x + width / 2.0, y + height / 2.0)
    }

    #[test]
    fn a_line_breaks_between_words() {
        let measure = |text: &str| text.chars().count() as f32;
        assert_eq!(wrapped("one two three", 7.0, &measure), ["one two", "three"]);
        assert_eq!(wrapped("abcdefghij k", 4.0, &measure), ["abcd", "efgh", "ij k"]);
        assert!(wrapped("  ", 4.0, &measure).is_empty());
    }

    #[test]
    fn everything_is_on_the_card_and_grows_with_what_is_listed() {
        let look = Look::now();
        let short = lay_out(&question(), &look);
        let mut long = question();
        long.groups[0].1 = (0..8).map(|at| format!("a-rather-long-program-name-{at}")).collect();
        long.groups.push(("Connects to", vec!["a.very.long.host.name.that.does.not.fit.on.one.line.example.org".into()]));
        let long = lay_out(&long, &look);
        assert!(long.height > short.height);
        for card in [&short, &long] {
            let (right, foot) = (MARGIN + WIDTH - PADDING, MARGIN + card.height - PADDING);
            for [x, y, width, height] in card.buttons {
                assert!(x >= MARGIN + PADDING && x + width <= right + 0.5 && y + height <= foot + 0.5);
            }
            for command in &card.drawn {
                if let Shape::Text { area, text, .. } = &command.shape {
                    assert!(area[0] + area[2] <= right + 0.5 && area[1] + area[3] <= foot, "{text}");
                }
            }
            // Side by side, the yes last.
            assert!(card.buttons[0][0] + card.buttons[0][2] < card.buttons[1][0]);
        }
    }

    #[test]
    fn only_a_deliberate_click_or_key_says_yes() {
        let look = Look::now();
        let mut dialog = Dialog::new(&question(), look);
        let title = question().title;
        // Too soon after it opened: a double click on what asked.
        assert_eq!(dialog.hear(OVERLAY_EVENT_CLICK, &title, &at(&dialog, 1), true), (false, None));
        assert_eq!(dialog.hear(OVERLAY_EVENT_KEY, &title, r#"{"key":"Enter"}"#, true), (false, None));
        // Enter with nothing chosen is nothing.
        assert_eq!(dialog.hear(OVERLAY_EVENT_KEY, &title, r#"{"key":"Enter"}"#, false), (false, None));
        assert_eq!(dialog.hear(OVERLAY_EVENT_CLICK, &title, &at(&dialog, 1), false), (true, Some(Answer::Allowed)));
        assert_eq!(dialog.hear(OVERLAY_EVENT_CLICK, &title, &at(&dialog, 0), false), (true, Some(Answer::Refused)));
        // On the card but on no button.
        let words = format!(r#"{{"x":{},"y":{},"button":"left"}}"#, MARGIN + 40.0, MARGIN + 30.0);
        assert_eq!(dialog.hear(OVERLAY_EVENT_CLICK, &title, &words, false), (false, None));
        // Beside it, on its shadow or on the dimmed window.
        assert_eq!(dialog.hear(OVERLAY_EVENT_CLICK, &title, r#"{"x":2,"y":2,"button":"left"}"#, false).1, Some(Answer::Refused));
        assert_eq!(dialog.hear(OVERLAY_EVENT_CLICK, SCRIM, r#"{"x":300,"y":200,"button":"left"}"#, false).1, Some(Answer::Refused));
        assert_eq!(dialog.hear(OVERLAY_EVENT_KEY, &title, r#"{"key":"Escape"}"#, false).1, Some(Answer::Refused));
    }

    #[test]
    fn the_keyboard_goes_between_the_buttons() {
        let mut dialog = Dialog::new(&question(), Look::now());
        let title = question().title;
        let mut press = |key: &str| dialog.hear(OVERLAY_EVENT_KEY, &title, key, false);
        assert_eq!(press(r#"{"key":"Tab","shift":false}"#), (true, None));
        assert_eq!(press(r#"{"key":"Tab","shift":false}"#), (true, None));
        assert_eq!(press(r#"{"key":"Enter"}"#), (true, Some(Answer::Allowed)));
        assert_eq!(press(r#"{"key":"Left"}"#), (true, None));
        assert_eq!(press(r#"{"key":"Space"}"#), (true, Some(Answer::Refused)));
    }

    #[test]
    fn the_button_under_the_mouse_lights() {
        let mut dialog = Dialog::new(&question(), Look::now());
        let title = question().title;
        let over = at(&dialog, 1);
        let resting = dialog.drawing();
        assert_eq!(dialog.hear(OVERLAY_EVENT_MOVE, &title, &over, true), (true, None));
        assert_eq!(dialog.hear(OVERLAY_EVENT_MOVE, &title, &over, false), (false, None));
        assert_ne!(dialog.drawing(), resting);
        assert_eq!(dialog.hear(OVERLAY_EVENT_LEAVE, &title, "{}", false), (true, None));
        assert_eq!(dialog.drawing(), resting);
    }
}
