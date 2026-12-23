//! "Copied", said over the top of Phoenix's window for a moment, as Phoenix
//! says it of what it copies itself: a plugin's item in a menu puts
//! something on the clipboard and has nothing else to show for it.

use super::{
    Font, Input, Placement,
    dialog::{Look, MARGIN, card, words},
    hide,
    measure::TextStyle,
    put, put_drawing,
};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// The host's own surfaces beside its dialogs: no plugin's generation is 0.
const HOST: u64 = 0;
const NAME: &str = "Copied";
const SHOWN: Duration = Duration::from_millis(1400);
const SIZE: (f32, f32) = (92.0, 36.0);
/// Under the title bar, as Phoenix's own.
const DOWN: f32 = 44.0;
const TEXT: TextStyle = TextStyle { font: Font::Text, size: 14.0, weight: 500, italic: false };

/// The last note shown: an earlier one does not take a later one away.
static LAST: AtomicU64 = AtomicU64::new(0);

pub(crate) fn copied() {
    let this = LAST.fetch_add(1, Ordering::AcqRel) + 1;
    let hiding = std::thread::Builder::new().name("protoncord-note".into()).stack_size(64 * 1024).spawn(move || {
        std::thread::sleep(SHOWN);
        if LAST.load(Ordering::Acquire) == this {
            hide(HOST, NAME);
        }
    });
    // One that could not be taken away again is not shown.
    if hiding.is_err() {
        return;
    }
    let look = Look::now();
    let mut drawn = card(SIZE, &look);
    drawn.push(words(NAME, [MARGIN, MARGIN, SIZE.0, SIZE.1], TEXT, 1, look.strong));
    let (width, height) = (SIZE.0 + MARGIN * 2.0, SIZE.1 + MARGIN * 2.0);
    put(HOST, NAME, Placement { cursor: false, at: (0.5, 0.0), x: 0.0, y: DOWN - MARGIN, width, height, input: Input::None });
    put_drawing(HOST, NAME, drawn);
}
