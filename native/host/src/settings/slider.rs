//! Sliders: a value dragged along a track.
//!
//! A page draws a slider as a line with a knob on it, on one of Phoenix's
//! buttons, and has Phoenix say where the button is (see
//! [`super::placed`]). The button is what makes it a slider:
//!
//! - Phoenix lays its window out again when the mouse goes down on a
//!   button, so a track that is laid out after a press on it is on screen
//!   now, and the drag is the slider's. A press where a slider was on a
//!   page no longer shown lays nothing out, and moves nothing.
//! - Phoenix says when the button was clicked, which is when a press that
//!   did not move is let go: the value is then where it was let go.
//!
//! The mouse's own messages come from [`super::field`]'s window procedure.
//! Whoever watches is told the slider's name, how far along its track the
//! mouse is (0 to 1) and whether the mouse was let go there: a page saves
//! what it shows only then.

use super::placed::{self, Place, What};
use std::sync::{Mutex, PoisonError};

/// How wide the knob is: its middle follows the mouse, and stays half of
/// this inside the line's ends.
pub(crate) const KNOB: f32 = 16.0;
/// How far inside the button's ends the line's are.
pub(crate) const INSET: f32 = 10.0;

/// A press on a track, until the button is let go.
#[derive(Clone, Copy)]
struct Drag {
    key: &'static str,
    /// What [`placed::clock`] read at the press.
    since: u64,
    /// The track was laid out after the press: it is on screen.
    live: bool,
}

static DRAG: Mutex<Option<Drag>> = Mutex::new(None);
static WATCHER: Mutex<Option<fn(&'static str, f32, bool)>> = Mutex::new(None);

/// Has `told` hear of every slider moved: its name, how far along it is
/// and whether that is where it was let go.
pub(crate) fn watch(told: fn(&'static str, f32, bool)) {
    *WATCHER.lock().unwrap_or_else(PoisonError::into_inner) = Some(told);
}

/// How far along a track at `place` the point `x` pixels across the
/// window is.
fn along(place: &Place, x: f32) -> f32 {
    let room = (place.width - 2.0 * INSET - KNOB).max(1.0);
    ((x - place.left - INSET - KNOB / 2.0) / room).clamp(0.0, 1.0)
}

fn tell(key: &'static str, x: f32, done: bool) {
    let Some(place) = placed::place(What::Slider(key)) else { return };
    let told = *WATCHER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(told) = told {
        told(key, along(&place, x), done);
    }
}

/// The left button went down at a point of the window.
pub(super) fn pressed(x: f32, y: f32) {
    let drag = placed::slider_at(x, y).map(|key| Drag { key, since: placed::clock(), live: false });
    *DRAG.lock().unwrap_or_else(PoisonError::into_inner) = drag;
}

/// The mouse moved to `x` pixels across the window, with the left button
/// `held` or not.
pub(super) fn moved(x: f32, held: bool) {
    let drag = {
        let mut guard = DRAG.lock().unwrap_or_else(PoisonError::into_inner);
        if !held {
            // The button was let go where the window did not see.
            *guard = None;
            return;
        }
        let Some(drag) = guard.as_mut() else { return };
        drag.live = drag.live || placed::laid_since(What::Slider(drag.key), drag.since);
        *drag
    };
    if drag.live {
        tell(drag.key, x, false);
    }
}

/// The left button was let go at `x` pixels across the window.
pub(super) fn released(x: f32) {
    let drag = DRAG.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(drag) = drag.filter(|drag| drag.live) {
        tell(drag.key, x, true);
    }
}

/// Phoenix said the slider's button was clicked, with the button let go at
/// `x` pixels across the window.
pub(crate) fn clicked(key: &'static str, x: f32) {
    tell(key, x, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_knobs_middle_follows_the_mouse_between_the_tracks_ends() {
        let place = Place { left: 100.0, top: 0.0, width: 236.0, height: 32.0, seen: [0.0, 0.0, 1000.0, 1000.0] };
        assert_eq!(along(&place, 0.0), 0.0);
        assert_eq!(along(&place, 118.0), 0.0);
        assert_eq!(along(&place, 218.0), 0.5);
        assert_eq!(along(&place, 318.0), 1.0);
        assert_eq!(along(&place, 5000.0), 1.0);
        // A track too short to slide along has one place.
        assert_eq!(along(&Place { width: 4.0, ..place }, 102.0), 0.0);
    }
}
