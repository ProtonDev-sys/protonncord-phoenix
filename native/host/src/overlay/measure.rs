//! How wide a line of text is, character by character, in the font Phoenix
//! draws a page's text in: what tells which character of a text field a
//! click is on.
//!
//! Measured with DirectWrite, which shapes Phoenix's own text, in gg sans
//! from Phoenix's executable or the family a theme put in its place. The
//! size is a nominal one: the field knows how wide Phoenix drew the text
//! and scales the measure to that, so a theme's text size, or a weight
//! other than the one assumed here, moves nothing.
//!
//! What the host's own dialogs draw (`dialog.rs`) is measured as it is
//! drawn: in the same font, size and weight ([`drawn`]).

use super::{Font, paint};
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{Mutex, PoisonError},
};
use windows::{
    Win32::Graphics::DirectWrite::*,
    core::{BOOL, HSTRING},
};

/// The size and weight measured at.
const SIZE: f32 = 16.0;
const WEIGHT: i32 = 500;
/// Phoenix's family for text, and Windows' where it was not found.
const PHOENIX: &str = "gg sans";
const WINDOWS: &str = "Segoe UI";
/// The most families kept: a theme's, and the ones before it.
const MOST_FORMATS: usize = 8;

/// How a line of text on a surface is drawn, as far as its width goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TextStyle {
    pub(super) font: Font,
    pub(super) size: f32,
    pub(super) weight: u32,
    pub(super) italic: bool,
}

struct Measurer {
    write: IDWriteFactory,
    /// Phoenix's fonts, when they were found.
    fonts: Option<IDWriteFontCollection>,
    formats: HashMap<&'static str, IDWriteTextFormat>,
    /// The formats surfaces' text is drawn in, by font, size, weight and
    /// whether it is italic.
    styles: HashMap<(Font, u32, u32, bool), IDWriteTextFormat>,
}

thread_local! {
    /// The measurer of the thread that asks, which is Phoenix's UI thread;
    /// `Some(None)` once it could not be made.
    static MEASURER: RefCell<Option<Option<Measurer>>> = const { RefCell::new(None) };
}

fn error(context: &str, error: windows::core::Error) -> String {
    format!("{context}: {error}")
}

impl Measurer {
    fn new() -> Result<Self, String> {
        // SAFETY: a plain factory call; the factory is owned by the measurer.
        let write: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED) }.map_err(|e| error("no DirectWrite", e))?;
        let fonts = super::paint::phoenix_fonts(&write).ok();
        Ok(Self { write, fonts, formats: HashMap::new(), styles: HashMap::new() })
    }

    /// A format in the family Phoenix draws text in now.
    fn format(&mut self) -> Result<IDWriteTextFormat, String> {
        let chosen = crate::fonts::chosen_text();
        let key = chosen.unwrap_or(PHOENIX);
        if let Some(format) = self.formats.get(key) {
            return Ok(format.clone());
        }
        if self.formats.len() >= MOST_FORMATS {
            self.formats.clear();
        }
        let phoenix = HSTRING::from(PHOENIX);
        // Phoenix's own family comes from its collection; a theme's is one
        // Windows has.
        let collection = self.fonts.as_ref().filter(|fonts| {
            let (mut index, mut exists) = (0u32, BOOL(0));
            // SAFETY: a lookup in the collection; outputs are locals.
            chosen.is_none() && unsafe { fonts.FindFamilyName(&phoenix, &mut index, &mut exists) }.is_ok() && exists.as_bool()
        });
        let family = match (chosen, collection) {
            (Some(chosen), _) => HSTRING::from(chosen),
            (None, Some(_)) => phoenix,
            (None, None) => HSTRING::from(WINDOWS),
        };
        // SAFETY: DirectWrite calls on objects the measurer owns.
        let format = unsafe {
            let format = self
                .write
                .CreateTextFormat(
                    &family,
                    collection,
                    DWRITE_FONT_WEIGHT(WEIGHT),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    SIZE,
                    &HSTRING::from("en-us"),
                )
                .map_err(|e| error("no text format", e))?;
            let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            format
        };
        self.formats.insert(key, format.clone());
        Ok(format)
    }

    fn edges(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let format = self.format()?;
        self.edges_as(&format, text)
    }

    /// [`Measurer::edges`] of text a surface draws in `style`.
    fn drawn(&mut self, text: &str, style: TextStyle) -> Result<Vec<f32>, String> {
        let key = (style.font, style.size.to_bits(), style.weight, style.italic);
        let format = match self.styles.get(&key) {
            Some(format) => format.clone(),
            None => {
                let format = paint::text_format(&self.write, self.fonts.as_ref(), style)?;
                // SAFETY: a plain setter on the new format.
                let _ = unsafe { format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) };
                self.styles.insert(key, format.clone());
                format
            }
        };
        self.edges_as(&format, text)
    }

    fn edges_as(&self, format: &IDWriteTextFormat, text: &str) -> Result<Vec<f32>, String> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        // A cluster is at least one unit long, so there are no more of
        // them than units.
        let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); wide.len()];
        let mut count = 0u32;
        // SAFETY: DirectWrite calls on objects this function owns; the
        // clusters are written into a buffer of the length given.
        unsafe {
            let layout =
                self.write.CreateTextLayout(&wide, format, 1.0e6, 1.0e3).map_err(|e| error("no text layout", e))?;
            if !clusters.is_empty() {
                layout.GetClusterMetrics(Some(&mut clusters), &mut count).map_err(|e| error("no cluster metrics", e))?;
            }
        }
        clusters.truncate(count as usize);
        Ok(edges_of(text, clusters.iter().map(|cluster| (usize::from(cluster.length), cluster.width))))
    }
}

/// Where each character of `text` starts and the last one ends, from the
/// `clusters` it was shaped into: how many UTF-16 units each holds, and
/// how wide it is. The characters of a cluster share its width evenly.
fn edges_of(text: &str, clusters: impl Iterator<Item = (usize, f32)>) -> Vec<f32> {
    let mut characters = text.chars();
    let mut edges = vec![0.0];
    let mut at = 0.0;
    for (mut units, width) in clusters {
        let mut held = 0usize;
        while units > 0 {
            let Some(character) = characters.next() else { break };
            units = units.saturating_sub(character.len_utf16());
            held += 1;
        }
        edges.extend((1..=held).map(|part| at + width * part as f32 / held as f32));
        at += width;
    }
    // Every character has an edge, whatever DirectWrite said of it.
    edges.extend(characters.map(|_| at));
    edges
}

/// Where each character of `text` starts when it is drawn on one line,
/// and where the last one ends: one more number than characters, the
/// first zero, in pixels at a nominal size. `None` where it cannot be
/// measured.
pub(crate) fn edges(text: &str) -> Option<Vec<f32>> {
    MEASURER.with(|measurer| {
        let mut measurer = measurer.borrow_mut();
        let measurer = measurer
            .get_or_insert_with(|| {
                Measurer::new()
                    .inspect_err(|why| crate::log("settings", "WARN", &format!("a click in a text field is placed by guess: {why}")))
                    .ok()
            })
            .as_mut()?;
        measurer.edges(text).ok()
    })
}

/// The measurer of the host's own dialogs, whichever thread each is shown
/// from, while one shows.
struct Shared(Measurer);

// SAFETY: DirectWrite's objects may be used from any thread; the mutex this
// is kept in lets one use them at a time.
unsafe impl Send for Shared {}

static DIALOGS: Mutex<Option<Shared>> = Mutex::new(None);

/// [`edges`] of text a surface draws in `style`, in its own pixels: guessed
/// where it cannot be measured.
pub(super) fn drawn(text: &str, style: TextStyle) -> Vec<f32> {
    let mut held = DIALOGS.lock().unwrap_or_else(PoisonError::into_inner);
    if held.is_none() {
        *held = Measurer::new().ok().map(Shared);
    }
    let count = text.chars().count();
    held.as_mut()
        .and_then(|shared| shared.0.drawn(text, style).ok())
        .filter(|edges| edges.len() == count + 1)
        .unwrap_or_else(|| (0..=count).map(|at| at as f32 * style.size * 0.58).collect())
}

/// Lets go of what [`drawn`] measures with, and the fonts it holds.
pub(super) fn forget() {
    *DIALOGS.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_share_the_width_of_their_cluster() {
        // Two letters, then a ligature of two, then an emoji of two units.
        let edges = edges_of("abfi\u{1f600}", [(1, 8.0), (1, 9.0), (2, 10.0), (2, 20.0)].into_iter());
        assert_eq!(edges, [0.0, 8.0, 17.0, 22.0, 27.0, 47.0]);
        // A character DirectWrite gave no cluster still has an edge.
        assert_eq!(edges_of("ab", [(1, 8.0)].into_iter()), [0.0, 8.0, 8.0]);
        assert_eq!(edges_of("", std::iter::empty()), [0.0]);
    }

    #[test]
    fn a_line_is_measured_left_to_right() {
        let edges = edges("Hello world").expect("DirectWrite measures text");
        assert_eq!(edges.len(), 12);
        assert!(edges.windows(2).all(|pair| pair[1] > pair[0]));
        // Sixteen-pixel text: eleven characters are tens of pixels wide.
        assert!((40.0..160.0).contains(&edges[11]), "{edges:?}");
    }

    #[test]
    fn a_surfaces_text_is_measured_as_it_is_drawn() {
        let plain = TextStyle { font: Font::Text, size: 14.0, weight: 400, italic: false };
        let wide = |style: TextStyle| *drawn("Hello world", style).last().unwrap();
        assert_eq!(drawn("Hello world", plain).len(), 12);
        assert!(wide(TextStyle { size: 28.0, ..plain }) > wide(plain) * 1.8);
        assert!(wide(TextStyle { weight: 700, ..plain }) > wide(plain));
        assert_eq!(drawn("", plain), [0.0]);
    }
}
