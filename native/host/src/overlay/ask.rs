//! A question over Phoenix's window: may this plugin do more? Drawn as one
//! of Discord's own dialogs, in its font and the theme's colours, with the
//! window dimmed behind it.
//!
//! Only the host asks here, and nothing a plugin does can answer or cover
//! it: a plugin's surfaces are out of the way while it shows, what is
//! clicked or typed in its first moment is left out (a second click on
//! what asked must not land on Allow), and nothing is chosen until the
//! user moves to it. Escape, or a click beside it, is a no.

use super::{
    Command, Font, Pointer,
    dialog::{self, Buttons, Ended, HEADING, HEADING_LINE, Heard, Look, MARGIN, PADDING, TEXT, TEXT_LINE, WIDTH, block, words},
    measure::TextStyle,
    text::lines_of,
};
use std::sync::{Mutex, PoisonError};

/// The host's question, among the surfaces: over everything else.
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

/// The dialog's two buttons, in the order the keyboard goes through them.
const BUTTONS: [(&str, Answer); 2] = [("Don't allow", Answer::Refused), ("Allow", Answer::Allowed)];

const SMALL_LINE: f32 = 16.0;
const SMALL: TextStyle = TextStyle { font: Font::Text, size: 12.0, weight: 400, italic: false };
const LISTED: TextStyle = TextStyle { font: Font::Code, size: 13.0, weight: 400, italic: false };

/// The question's card as it is laid out: everything but its buttons,
/// drawn.
struct Card {
    height: f32,
    drawn: Vec<Command>,
}

/// Lays `question` out on a card whose top left corner is at `MARGIN`, and
/// puts `buttons` on it.
fn lay_out(question: &Question, buttons: &mut Buttons, look: &Look) -> Card {
    const PILL: f32 = 24.0;
    const PILL_GAP: f32 = 6.0;
    /// The most one character of a font for code takes, 13 pixels tall.
    const CODE: f32 = 7.8;
    let left = MARGIN + PADDING;
    let room = WIDTH - 2.0 * PADDING;
    let mut down = MARGIN + PADDING;
    let mut over = Vec::new();
    for line in lines_of(&question.title, HEADING, room) {
        over.push(words(&line, [left, down, room, HEADING_LINE], HEADING, 0, look.strong));
        down += HEADING_LINE;
    }
    if !question.reason.is_empty() {
        down += 6.0;
        let said = format!("\u{201c}{}\u{201d}", question.reason);
        for line in lines_of(&said, TEXT, room) {
            over.push(words(&line, [left, down, room, TEXT_LINE], TEXT, 0, look.text));
            down += TEXT_LINE;
        }
    }
    for (heading, listed) in &question.groups {
        down += 16.0;
        let top = down;
        let inside = left + 12.0;
        let within = room - 24.0;
        down += 10.0;
        let mut rows = vec![words(heading, [inside, down, within, SMALL_LINE], TextStyle { weight: 600, ..SMALL }, 0, look.muted)];
        down += SMALL_LINE + 8.0;
        let mut across = 0.0;
        for name in listed {
            let wide = (name.chars().count() as f32 * CODE + 16.0).min(within);
            if across > 0.0 && across + wide > within {
                across = 0.0;
                down += PILL + PILL_GAP;
            }
            rows.push(block([inside + across, down, wide, PILL], 6.0, look.pill));
            rows.push(words(name, [inside + across + 8.0, down, wide - 8.0, PILL], LISTED, 0, look.strong));
            across += wide + PILL_GAP;
        }
        down += PILL + 12.0;
        over.push(block([left, top, room, down - top], 8.0, look.panel));
        over.extend(rows);
    }
    if !question.note.is_empty() {
        down += 12.0;
        for line in lines_of(&question.note, SMALL, room) {
            over.push(words(&line, [left, down, room, SMALL_LINE], SMALL, 0, look.muted));
            down += SMALL_LINE;
        }
    }
    down += 20.0;
    down += buttons.place(left, down, room) + PADDING;
    let height = (down - MARGIN).ceil();
    let mut drawn = dialog::card((WIDTH, height), look);
    drawn.extend(over);
    Card { height, drawn }
}

/// The dialog as it stands.
struct Dialog {
    card: Card,
    look: Look,
    buttons: Buttons,
}

impl Dialog {
    fn new(question: &Question, look: Look) -> Self {
        let list = BUTTONS.iter().map(|(label, answer)| ((*label).to_owned(), *answer == Answer::Allowed)).collect();
        let mut buttons = Buttons::new(list);
        Self { card: lay_out(question, &mut buttons, &look), look, buttons }
    }
}

impl dialog::Dialog for Dialog {
    type Answer = Answer;

    fn fit(&mut self, most: (f32, f32)) -> bool {
        self.size().0 <= most.0 && self.size().1 <= most.1
    }

    fn size(&self) -> (f32, f32) {
        (WIDTH, self.card.height)
    }

    fn drawing(&self) -> Vec<Command> {
        let mut drawn = self.card.drawn.clone();
        self.buttons.draw(&self.look, &mut drawn);
        drawn
    }

    fn hear(&mut self, heard: &Heard, deaf: bool) -> (bool, Option<Answer>) {
        let (changed, pressed) = match heard {
            Heard::Moved { x, y, .. } => (self.buttons.light(self.buttons.at(*x, *y)), None),
            Heard::Left => (self.buttons.light(None), None),
            _ if deaf => (false, None),
            Heard::Beside => return (false, Some(Answer::Refused)),
            Heard::Pressed { x, y, .. } if !dialog::on_card(self.size(), *x, *y) => return (false, Some(Answer::Refused)),
            Heard::Pressed { x, y, .. } => self.buttons.press(self.buttons.at(*x, *y)),
            Heard::Key { key, .. } if key == "Escape" => return (false, Some(Answer::Refused)),
            Heard::Key { key, shift, .. } => self.buttons.key(key, *shift, false),
            _ => (false, None),
        };
        (changed, pressed.map(|at| BUTTONS[at].1))
    }

    fn pressed(&self) -> bool {
        self.buttons.pressed.is_some()
    }

    fn hints(&self) -> (Pointer, Option<(f32, f32)>) {
        (if self.buttons.lit.is_some() { Pointer::Hand } else { Pointer::Arrow }, None)
    }
}

/// One question at a time; another waits for its turn.
static ASKING: Mutex<()> = Mutex::new(());

/// Asks the user `question` over Phoenix's window and waits for the answer:
/// a no if `active` stops meanwhile. `None` when there is no window to ask
/// in, or it is too small.
pub(crate) fn ask(question: &Question, active: &dyn Fn() -> bool) -> Option<Answer> {
    let _turn = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut dialog = Dialog::new(question, Look::now());
    Some(match dialog::run(HOST, &question.title, &mut dialog, dialog::TICK, active)? {
        Ended::Answered(answer) => answer,
        Ended::Unwanted => Answer::Refused,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::{Shape, dialog::Dialog as _};
    use protoncord_phoenix_api::{OVERLAY_EVENT_CLICK, OVERLAY_EVENT_KEY, OVERLAY_EVENT_LEAVE, OVERLAY_EVENT_MOVE};

    fn question() -> Question {
        Question {
            title: "Let TabComplete run 2 programs?".into(),
            reason: "To install yaml-language-server and use it in code blocks".into(),
            groups: vec![("Runs on this PC as you, outside the sandbox", vec!["npm".into(), "node".into()])],
            note: "You can take this back on TabComplete's Permissions page.".into(),
        }
    }

    fn at(dialog: &Dialog, button: usize) -> String {
        let [x, y, width, height] = dialog.buttons.areas[button];
        format!(r#"{{"x":{},"y":{},"button":"left"}}"#, x + width / 2.0, y + height / 2.0)
    }

    /// What `dialog` makes of an event its surface told of.
    fn hear(dialog: &mut Dialog, kind: u32, json: &str, deaf: bool) -> (bool, Option<Answer>) {
        Heard::read(kind, &question().title, json).map_or((false, None), |heard| dialog.hear(&heard, deaf))
    }

    fn pressed(dialog: &mut Dialog, button: usize, deaf: bool) -> (bool, Option<Answer>) {
        let at = at(dialog, button);
        hear(dialog, OVERLAY_EVENT_CLICK, &at, deaf)
    }

    #[test]
    fn everything_is_on_the_card_and_grows_with_what_is_listed() {
        let look = Look::now();
        let short = Dialog::new(&question(), look);
        let mut long = question();
        long.groups[0].1 = (0..8).map(|at| format!("a-rather-long-program-name-{at}")).collect();
        long.groups.push(("Connects to", vec!["a.very.long.host.name.that.does.not.fit.on.one.line.example.org".into()]));
        let mut long = Dialog::new(&long, look);
        assert!(long.card.height > short.card.height);
        for Dialog { card, buttons, .. } in [&short, &long] {
            let (right, foot) = (MARGIN + WIDTH - PADDING, MARGIN + card.height - PADDING);
            for [x, y, width, height] in buttons.areas.iter().copied() {
                assert!(x >= MARGIN + PADDING && x + width <= right + 0.5 && y + height <= foot + 0.5);
            }
            for command in &card.drawn {
                if let Shape::Text { area, text, .. } = &command.shape {
                    assert!(area[0] + area[2] <= right + 0.5 && area[1] + area[3] <= foot, "{text}");
                }
            }
            // Side by side, the yes last.
            assert!(buttons.areas[0][0] + buttons.areas[0][2] < buttons.areas[1][0]);
        }
        // It is asked only where all of it can be seen.
        let (width, height) = long.size();
        assert!(long.fit((width, height)) && !long.fit((width - 1.0, height)) && !long.fit((width, height - 1.0)));
    }

    #[test]
    fn only_a_deliberate_click_or_key_says_yes() {
        let look = Look::now();
        let mut dialog = Dialog::new(&question(), look);
        // Too soon after it opened: a double click on what asked.
        assert_eq!(pressed(&mut dialog, 1, true), (false, None));
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_KEY, r#"{"key":"Enter"}"#, true), (false, None));
        // Enter with nothing chosen is nothing.
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_KEY, r#"{"key":"Enter"}"#, false), (false, None));
        assert_eq!(pressed(&mut dialog, 1, false), (true, Some(Answer::Allowed)));
        assert_eq!(pressed(&mut dialog, 0, false), (true, Some(Answer::Refused)));
        // On the card but on no button.
        let words = format!(r#"{{"x":{},"y":{},"button":"left"}}"#, MARGIN + 40.0, MARGIN + 30.0);
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_CLICK, &words, false), (false, None));
        // Beside it, on its shadow or on the dimmed window.
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_CLICK, r#"{"x":2,"y":2,"button":"left"}"#, false).1, Some(Answer::Refused));
        assert_eq!(dialog.hear(&Heard::Beside, false).1, Some(Answer::Refused));
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_KEY, r#"{"key":"Escape"}"#, false).1, Some(Answer::Refused));
    }

    #[test]
    fn the_keyboard_goes_between_the_buttons() {
        let mut dialog = Dialog::new(&question(), Look::now());
        let mut press = |key: &str| hear(&mut dialog, OVERLAY_EVENT_KEY, key, false);
        assert_eq!(press(r#"{"key":"Tab","shift":false}"#), (true, None));
        assert_eq!(press(r#"{"key":"Tab","shift":false}"#), (true, None));
        assert_eq!(press(r#"{"key":"Enter"}"#), (true, Some(Answer::Allowed)));
        assert_eq!(press(r#"{"key":"Left"}"#), (true, None));
        assert_eq!(press(r#"{"key":"Space"}"#), (true, Some(Answer::Refused)));
    }

    #[test]
    fn the_button_under_the_mouse_lights() {
        let mut dialog = Dialog::new(&question(), Look::now());
        let over = at(&dialog, 1);
        let resting = dialog.drawing();
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_MOVE, &over, true), (true, None));
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_MOVE, &over, false), (false, None));
        assert_ne!(dialog.drawing(), resting);
        assert_eq!(hear(&mut dialog, OVERLAY_EVENT_LEAVE, "{}", false), (true, None));
        assert_eq!(dialog.drawing(), resting);
    }
}
