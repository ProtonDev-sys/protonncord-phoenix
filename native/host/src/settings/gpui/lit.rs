//! What lights under the mouse on a ProtonnCord page: the cards that are
//! pressed as a whole, and the icons.
//!
//! Phoenix's own buttons light by themselves. A card is made of the host's
//! elements, so the host keeps where each row of cards was laid out (see
//! [`super::super::placed`]) and draws the page again when the mouse goes
//! from one card to another. Which card of a row it is on follows from how
//! many there are: they are equally wide.

use super::super::{
    field::{self, Mouse},
    native, placed, sidebar,
};
use super::What;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Rows of cards that can light: the places there are to keep are few, and
/// a page also has fields and dropdowns. Those past it just do not light.
const MOST_ROWS: usize = 180;

/// Something that lights: a card by its row down the page and its column,
/// or an icon by its element ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Over {
    Card(u16, usize),
    Icon(&'static str),
}

struct Lit {
    /// Where the mouse is in the window.
    pointer: Option<(f32, f32)>,
    over: Option<Over>,
    /// Each row of cards on the page: how many it has room for, and what is
    /// between two.
    rows: Vec<(usize, f32)>,
    /// When the page was last drawn, by [`placed::clock`]: what was laid
    /// out before is not on it.
    drawn: u64,
}

static LIT: Mutex<Lit> = Mutex::new(Lit { pointer: None, over: None, rows: Vec::new(), drawn: 0 });

fn state() -> MutexGuard<'static, Lit> {
    LIT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A page is about to be drawn.
pub(super) fn page() {
    field::watch_mouse(mouse);
    placed::watch(moved);
    let mut lit = state();
    lit.rows.clear();
    lit.drawn = placed::clock();
}

/// The next row of cards down the page, with room for `columns`, `gap`
/// apart: what it is to be placed as, and which of its cards is lit.
pub(super) fn row(columns: usize, gap: f32) -> (Option<What<'static>>, Option<usize>) {
    let mut lit = state();
    if lit.rows.len() >= MOST_ROWS {
        return (None, None);
    }
    let number = lit.rows.len() as u16;
    lit.rows.push((columns, gap));
    let column = match lit.over {
        Some(Over::Card(row, column)) if row == number => Some(column),
        _ => None,
    };
    (Some(What::Cards(number)), column)
}

/// Whether the icon with this element ID is lit.
pub(super) fn icon(id: &'static str) -> bool {
    state().over == Some(Over::Icon(id))
}

/// Which of a row's `columns` cards, `gap` apart, is `across` a row `width`
/// wide. `None` between two of them.
fn column_at(across: f32, width: f32, columns: usize, gap: f32) -> Option<usize> {
    let step = (width + gap) / columns as f32;
    let column = (across / step).floor();
    (across >= 0.0 && across < width && across - column * step < step - gap).then_some(column as usize)
}

impl Lit {
    /// What the mouse is on. An icon is on a card, and lights by itself.
    fn find(&self) -> Option<Over> {
        let (x, y) = self.pointer?;
        // What a list lies over is not what the mouse is on.
        if !sidebar::shown() || super::select_is_open() || native::searching() {
            return None;
        }
        let mut found = None;
        for (what, place) in placed::laid_at(x, y, self.drawn) {
            match what {
                What::Icon(id) => return Some(Over::Icon(id)),
                What::Cards(row) => {
                    let column = self.rows.get(usize::from(row)).and_then(|&(columns, gap)| column_at(x - place.left, place.width, columns, gap));
                    found = column.map(|column| Over::Card(row, column)).or(found);
                }
                _ => {}
            }
        }
        found
    }

    /// Lights what the mouse is on. Whether the page is to be drawn again.
    fn follow(&mut self) -> bool {
        let over = self.find();
        std::mem::replace(&mut self.over, over) != over
    }
}

/// The mouse in Phoenix's window.
fn mouse(did: Mouse) {
    let changed = {
        let mut lit = state();
        match did {
            Mouse::Wheeled => false,
            Mouse::Left => {
                lit.pointer = None;
                lit.follow()
            }
            Mouse::Moved(x, y) => {
                lit.pointer = Some((x, y));
                lit.follow()
            }
        }
    };
    if changed {
        crate::palette::refresh_windows_ui();
        crate::window::refresh();
    }
}

/// Phoenix laid something out somewhere new: the wheel turned the page under
/// the mouse, or a search left other cards there. This runs while Phoenix
/// draws, so the redraw is only asked for.
fn moved(what: What<'static>) {
    if !matches!(what, What::Cards(_) | What::Icon(_)) {
        return;
    }
    let changed = {
        let mut lit = state();
        let here = lit.pointer.is_some_and(|(x, y)| placed::place(what).is_some_and(|place| place.holds(x, y)));
        here && lit.follow()
    };
    if changed {
        crate::window::refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::column_at;

    #[test]
    fn a_card_is_lit_by_where_in_its_row_the_mouse_is() {
        // Two cards of 343 with 10 between them.
        assert_eq!(column_at(0.0, 696.0, 2, 10.0), Some(0));
        assert_eq!(column_at(342.0, 696.0, 2, 10.0), Some(0));
        assert_eq!(column_at(348.0, 696.0, 2, 10.0), None);
        assert_eq!(column_at(354.0, 696.0, 2, 10.0), Some(1));
        assert_eq!(column_at(695.0, 696.0, 2, 10.0), Some(1));
        assert_eq!(column_at(696.0, 696.0, 2, 10.0), None);
        assert_eq!(column_at(-1.0, 696.0, 2, 10.0), None);
        assert_eq!(column_at(500.0, 696.0, 1, 10.0), Some(0));
        assert_eq!(column_at(480.0, 696.0, 3, 10.0), Some(2));
    }
}
