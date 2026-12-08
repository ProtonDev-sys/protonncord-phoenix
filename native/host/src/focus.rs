//! The keyboard focus ring in a theme's colours.
//!
//! Phoenix draws the ring round whatever has keyboard focus as a quad with
//! a border in one fixed colour, #00b0f4, in every theme: its own
//! `border-focus` token (#6aa8f4 in its dark theme) is not used for it, so
//! no token reaches it. With a theme that sets `border-focus`, or turns
//! saturation down, the ring's border is painted as the theme asks while
//! GPUI uploads its quads (`backdrop.rs` sees every upload).

use crate::backdrop::{hsl_to_rgb, rgb_to_hsl};
use std::sync::{
    PoisonError, RwLock,
    atomic::{AtomicBool, Ordering},
};

/// The ring's colour as Phoenix draws it.
const RING: [u8; 3] = [0x00, 0xb0, 0xf4];
/// How far a channel may be from it, out of 255, after GPUI's colour
/// conversions.
const NEAR: f32 = 1.5;

/// `u32` indices into a quad (160 bytes): its border colour (`Hsla`) and
/// its border widths.
const BORDER_COLOUR: usize = 28;
const BORDER_WIDTHS: usize = 36;
const QUAD_WORDS: usize = 40;
const UNUSED: u32 = u32::MAX;

/// The ring's colour (hue, saturation, lightness, alpha), when it changes.
static FOCUS: RwLock<Option<[f32; 4]>> = RwLock::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Paints the ring in `colour` (RGBA), and at `saturation`, from the next
/// frame; Phoenix's own colour at full saturation leaves it alone. Returns
/// whether it changed.
pub(crate) fn set(colour: Option<u32>, saturation: f32) -> bool {
    let focus = ring(colour, saturation);
    let mut current = FOCUS.write().unwrap_or_else(PoisonError::into_inner);
    if *current == focus {
        return false;
    }
    *current = focus;
    ACTIVE.store(focus.is_some(), Ordering::Release);
    true
}

/// What the ring becomes, if anything.
fn ring(colour: Option<u32>, saturation: f32) -> Option<[f32; 4]> {
    let saturation = if saturation.is_finite() { saturation.clamp(0.0, 1.0) } else { 1.0 };
    let (rgb, alpha) = match colour {
        Some(rgba) => {
            let [red, green, blue, alpha] = rgba.to_be_bytes();
            ([red, green, blue], f32::from(alpha) / 255.0)
        }
        None if saturation < 1.0 => (RING, 1.0),
        None => return None,
    };
    let [hue, own, lightness] = rgb_to_hsl(rgb.map(|channel| f32::from(channel) / 255.0));
    Some([hue, own * saturation, lightness, alpha])
}

/// Whether quads are to be changed.
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Repaints the ring in quads GPUI wrote; records still `UNUSED` are not
/// its.
pub(crate) fn apply(quads: &mut [u32]) {
    let Some(focus) = *FOCUS.read().unwrap_or_else(PoisonError::into_inner) else {
        return;
    };
    apply_with(focus, quads);
}

fn apply_with(focus: [f32; 4], quads: &mut [u32]) {
    let ring = RING.map(|channel| f32::from(channel) / 255.0);
    for quad in quads.chunks_exact_mut(QUAD_WORDS) {
        if quad[0] == UNUSED {
            continue;
        }
        let bordered = quad[BORDER_WIDTHS..BORDER_WIDTHS + 4].iter().any(|&width| f32::from_bits(width) > 0.0);
        if !bordered {
            continue;
        }
        let [hue, saturation, lightness, alpha] = [0, 1, 2, 3].map(|at| f32::from_bits(quad[BORDER_COLOUR + at]));
        if !(alpha > 0.0) {
            continue;
        }
        let rgb = hsl_to_rgb([hue, saturation, lightness]);
        if !rgb.iter().zip(ring).all(|(have, want)| (have - want).abs() * 255.0 <= NEAR) {
            continue;
        }
        quad[BORDER_COLOUR..BORDER_COLOUR + 3].copy_from_slice(&[focus[0], focus[1], focus[2]].map(f32::to_bits));
        quad[BORDER_COLOUR + 3] = (alpha.min(1.0) * focus[3]).to_bits();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(border: [f32; 4], width: f32) -> Vec<u32> {
        let mut quad = vec![0u32; QUAD_WORDS];
        quad[0] = 7;
        quad[BORDER_COLOUR..BORDER_COLOUR + 4].copy_from_slice(&border.map(f32::to_bits));
        quad[BORDER_WIDTHS..BORDER_WIDTHS + 4].copy_from_slice(&[width; 4].map(f32::to_bits));
        quad
    }

    fn border(quad: &[u32]) -> [f32; 4] {
        [0, 1, 2, 3].map(|at| f32::from_bits(quad[BORDER_COLOUR + at]))
    }

    #[test]
    fn repaints_only_the_ring() {
        let [hue, saturation, lightness] = rgb_to_hsl(RING.map(|channel| f32::from(channel) / 255.0));
        let ring = [hue, saturation, lightness, 1.0];
        // A theme's `border-focus`: a teal.
        let focus = super::ring(Some(0x4fe3_c1ff), 1.0).unwrap();
        let mut quads = quad(ring, 2.0);
        // The same colour as a fill, with no border, is not a ring.
        quads.extend(quad(ring, 0.0));
        // Nor is another border.
        quads.extend(quad([0.6, 0.5, 0.5, 1.0], 2.0));
        let mut unused = quad(ring, 2.0);
        unused[0] = UNUSED;
        quads.extend(unused);
        let before = quads.clone();
        apply_with(focus, &mut quads);
        assert_eq!(border(&quads), focus);
        assert_eq!(quads[QUAD_WORDS..], before[QUAD_WORDS..]);
    }

    #[test]
    fn follows_saturation_and_otherwise_stays() {
        assert_eq!(super::ring(None, 1.0), None);
        let grey = super::ring(None, 0.0).unwrap();
        assert_eq!(grey[1], 0.0);
        let half = super::ring(Some(0xff00_0080), 0.5).unwrap();
        assert_eq!(half[1], 0.5);
        assert!((half[3] - 128.0 / 255.0).abs() < 1e-6);
        assert!(set(Some(0x4fe3_c1ff), 1.0));
        assert!(active());
        assert!(!set(Some(0x4fe3_c1ff), 1.0));
        assert!(set(None, 1.0));
        assert!(!active());
    }
}
