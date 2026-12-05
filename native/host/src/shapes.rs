//! A theme's corner radii and shadows, changed as GPUI uploads its scene.
//!
//! GPUI draws rectangles, shadows and images from instance buffers it fills
//! each frame (`backdrop.rs` sees every upload, through the context's `Map`
//! and `Unmap`). Their layouts are in the reflection data of Phoenix's
//! shaders, and are the same in 0.1.0.2208 and 0.1.0.2498:
//!
//! - a quad, 160 bytes: order, border style, bounds, content mask, fill,
//!   border colour, then the corner radii at +128 (top left, top right,
//!   bottom right, bottom left) and the border widths;
//! - a shadow, 112 bytes: order, blur radius, bounds at +8, corner radii at
//!   +24, content mask, colour (`Hsla`) at +56, then the bounds and radii of
//!   the shape an inset shadow is cut from, at +72 and +88, and whether it
//!   is inset;
//! - an image (a polychrome sprite), 96 bytes: order, its atlas tile,
//!   grayscale and opacity, bounds at +48, content mask and corner radii at
//!   +80.
//!
//! Path fills and text (monochrome sprites) are 112 bytes too; `is_shadow`
//! tells them apart. A record's first word tells a path from a shadow: a
//! shadow's is its draw order, a small whole number, where a path's is the
//! `f32` left edge of its bounds.
//!
//! A corner is changed only where it is rounded and not round: a radius of
//! half the shape's shorter side or more makes avatars, status dots and
//! pills, which stay as they are.

use std::sync::{
    PoisonError, RwLock,
    atomic::{AtomicBool, Ordering},
};

/// How corners are rounded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Radius {
    /// Every radius times this.
    Scale(f32),
    /// No radius over this many pixels, at 100% display scaling.
    Cap(f32),
}

/// What becomes of shadows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Shadows {
    Off,
    /// Every shadow in this colour (hue, saturation, lightness), its own
    /// opacity times the alpha.
    Colour { hsl: [f32; 3], alpha: f32 },
}

impl Radius {
    /// As `theme.json` writes it: a scale, or pixels such as `"4px"`.
    pub(crate) fn to_json(self) -> serde_json::Value {
        match self {
            Self::Scale(scale) => serde_json::json!(scale),
            Self::Cap(pixels) => serde_json::json!(format!("{pixels}px")),
        }
    }
}

impl Shadows {
    /// As `theme.json` writes it: `true` for Phoenix's own shadows, `false`
    /// for none, or a colour.
    pub(crate) fn to_json(shadows: Option<Self>) -> serde_json::Value {
        match shadows {
            None => serde_json::json!(true),
            Some(Self::Off) => serde_json::json!(false),
            Some(Self::Colour { hsl, alpha }) => {
                let [red, green, blue] = crate::backdrop::hsl_to_rgb(hsl).map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8);
                let alpha = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
                serde_json::json!(format!("#{red:02x}{green:02x}{blue:02x}{alpha:02x}"))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Shapes {
    pub(crate) radius: Option<Radius>,
    pub(crate) shadows: Option<Shadows>,
}

static SHAPES: RwLock<Shapes> = RwLock::new(Shapes { radius: None, shadows: None });
/// Whether `SHAPES` changes anything, for the per-frame hooks.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The largest scale of a radius.
pub(crate) const MAX_SCALE: f32 = 3.0;
/// The largest cap, in pixels.
pub(crate) const MAX_CAP: f32 = 64.0;

pub(crate) const QUAD_SIZE: u32 = 160;
pub(crate) const SHADOW_SIZE: u32 = 112;
pub(crate) const SPRITE_SIZE: u32 = 96;
/// `u32` indices into each record.
const QUAD_BOUNDS: usize = 2;
const QUAD_RADII: usize = 32;
const SHADOW_BOUNDS: usize = 2;
const SHADOW_RADII: usize = 6;
const SHADOW_COLOUR: usize = 14;
const SHADOW_SHAPE: usize = 18;
const SHADOW_SHAPE_RADII: usize = 22;
const SPRITE_BOUNDS: usize = 12;
const SPRITE_RADII: usize = 20;
/// The order the hooks write over every record of a buffer GPUI maps:
/// GPUI fills only the records of its scene, and the rest keep this.
pub(crate) const UNUSED: u32 = u32::MAX;
/// Draw orders are counted from 1, and stay far below this.
const MAX_ORDER: u32 = 1 << 20;

/// Uses `shapes` from the next frame. Returns whether they changed.
pub(crate) fn set(shapes: Shapes) -> bool {
    let mut current = SHAPES.write().unwrap_or_else(PoisonError::into_inner);
    if *current == shapes {
        return false;
    }
    *current = shapes;
    ACTIVE.store(shapes != Shapes::default(), Ordering::Release);
    true
}

/// Whether uploads are to be changed.
pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn current() -> Shapes {
    *SHAPES.read().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a record of a buffer `stride` bytes apart is one this changes.
pub(crate) fn handles(stride: u32) -> bool {
    matches!(stride, QUAD_SIZE | SHADOW_SIZE | SPRITE_SIZE)
}

/// Changes the records GPUI wrote into a buffer of `stride`-byte records,
/// for a window at `dpi` dots per inch.
pub(crate) fn apply(words: &mut [u32], stride: u32, dpi: f32) {
    apply_with(current(), words, stride, dpi);
}

fn apply_with(shapes: Shapes, words: &mut [u32], stride: u32, dpi: f32) {
    let pixels = if dpi.is_finite() && dpi > 0.0 { dpi / 96.0 } else { 1.0 };
    let length = stride as usize / 4;
    for record in words.chunks_exact_mut(length) {
        if record[0] == UNUSED {
            continue;
        }
        match stride {
            QUAD_SIZE => {
                if let Some(radius) = shapes.radius {
                    round(record, QUAD_BOUNDS, QUAD_RADII, radius, pixels);
                }
            }
            SHADOW_SIZE if is_shadow(record) => {
                if let Some(radius) = shapes.radius {
                    round(record, SHADOW_BOUNDS, SHADOW_RADII, radius, pixels);
                    round(record, SHADOW_SHAPE, SHADOW_SHAPE_RADII, radius, pixels);
                }
                match shapes.shadows {
                    Some(Shadows::Off) => record[SHADOW_COLOUR + 3] = 0,
                    Some(Shadows::Colour { hsl, alpha }) => {
                        let own = f32::from_bits(record[SHADOW_COLOUR + 3]);
                        let own = if own.is_finite() { own.clamp(0.0, 1.0) } else { 0.0 };
                        record[SHADOW_COLOUR..SHADOW_COLOUR + 3].copy_from_slice(&hsl.map(f32::to_bits));
                        record[SHADOW_COLOUR + 3] = (own * alpha).to_bits();
                    }
                    None => {}
                }
            }
            SPRITE_SIZE => {
                if let Some(radius) = shapes.radius {
                    round(record, SPRITE_BOUNDS, SPRITE_RADII, radius, pixels);
                }
            }
            _ => {}
        }
    }
}

/// Whether a 112-byte record is a shadow. Path fills and text (a
/// monochrome sprite: order, padding, bounds, content mask, colour, then
/// its atlas tile's texture index, kind, tile ID and padding, all whole
/// numbers, at +56) share the size. A shadow's first word is its draw
/// order, where a path's is an `f32`; its words at +56 are its colour, four
/// numbers from 0 to 1 with an alpha above 0, where a sprite's tile fields
/// are 0 or tiny as floats, and its padding is no alpha.
fn is_shadow(record: &[u32]) -> bool {
    /// The least positive `f32` that is not subnormal.
    const NORMAL: u32 = 0x0080_0000;
    let colour = &record[SHADOW_COLOUR..SHADOW_COLOUR + 4];
    (1..MAX_ORDER).contains(&record[0])
        && colour.iter().all(|&bits| (bits == 0 || bits >= NORMAL) && (0.0..=1.0).contains(&f32::from_bits(bits)))
        && colour[3] != 0
}

/// Rounds the four corners at `radii` of the shape whose bounds (x, y,
/// width, height) are at `bounds`, as `radius` says.
fn round(record: &mut [u32], bounds: usize, radii: usize, radius: Radius, pixels: f32) {
    let (width, height) = (f32::from_bits(record[bounds + 2]), f32::from_bits(record[bounds + 3]));
    let half = width.min(height) / 2.0;
    if !(half > 0.0 && half.is_finite()) {
        return;
    }
    for corner in &mut record[radii..radii + 4] {
        let old = f32::from_bits(*corner);
        // Square corners, round shapes, and anything not a number stay.
        if !(old > 0.0) || old >= half - 0.5 || !old.is_finite() {
            continue;
        }
        let new = match radius {
            Radius::Scale(scale) => old * scale,
            Radius::Cap(cap) => old.min(cap * pixels),
        };
        *corner = new.clamp(0.0, half).to_bits();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(bounds: [f32; 4], radii: [f32; 4]) -> Vec<u32> {
        let mut record = vec![0u32; QUAD_SIZE as usize / 4];
        record[0] = 1;
        record[QUAD_BOUNDS..QUAD_BOUNDS + 4].copy_from_slice(&bounds.map(f32::to_bits));
        record[QUAD_RADII..QUAD_RADII + 4].copy_from_slice(&radii.map(f32::to_bits));
        record
    }

    fn radii(record: &[u32], at: usize) -> [f32; 4] {
        [0, 1, 2, 3].map(|corner| f32::from_bits(record[at + corner]))
    }

    #[test]
    fn scales_and_caps_corners_but_keeps_round_shapes_round() {
        let mut card = quad([0.0, 0.0, 200.0, 100.0], [8.0, 8.0, 0.0, 8.0]);
        round(&mut card, QUAD_BOUNDS, QUAD_RADII, Radius::Scale(0.5), 1.0);
        assert_eq!(radii(&card, QUAD_RADII), [4.0, 4.0, 0.0, 4.0]);
        round(&mut card, QUAD_BOUNDS, QUAD_RADII, Radius::Scale(100.0), 1.0);
        assert_eq!(radii(&card, QUAD_RADII), [50.0, 50.0, 0.0, 50.0]);
        let mut capped = quad([0.0, 0.0, 200.0, 100.0], [12.0; 4]);
        round(&mut capped, QUAD_BOUNDS, QUAD_RADII, Radius::Cap(4.0), 1.5);
        assert_eq!(radii(&capped, QUAD_RADII), [6.0; 4]);
        // An avatar or a pill: half its height.
        let mut avatar = quad([0.0, 0.0, 32.0, 32.0], [16.0; 4]);
        round(&mut avatar, QUAD_BOUNDS, QUAD_RADII, Radius::Scale(0.0), 1.0);
        assert_eq!(radii(&avatar, QUAD_RADII), [16.0; 4]);
        let mut pill = quad([0.0, 0.0, 80.0, 24.0], [9999.0; 4]);
        round(&mut pill, QUAD_BOUNDS, QUAD_RADII, Radius::Cap(2.0), 1.0);
        assert_eq!(radii(&pill, QUAD_RADII), [9999.0; 4]);
    }

    #[test]
    fn changes_only_what_gpui_wrote() {
        let shapes = Shapes { radius: Some(Radius::Scale(0.0)), shadows: Some(Shadows::Off) };
        let mut buffer = quad([0.0, 0.0, 100.0, 100.0], [8.0; 4]);
        buffer.extend(quad([0.0, 0.0, 100.0, 100.0], [8.0; 4]));
        buffer[QUAD_SIZE as usize / 4] = UNUSED;
        apply_with(shapes, &mut buffer, QUAD_SIZE, 96.0);
        assert_eq!(radii(&buffer, QUAD_RADII), [0.0; 4]);
        assert_eq!(radii(&buffer, QUAD_SIZE as usize / 4 + QUAD_RADII), [8.0; 4]);
        assert!(set(shapes));
        assert!(active());
        assert!(!set(shapes));
        assert!(set(Shapes::default()));
        assert!(!active());
    }

    #[test]
    fn turns_off_or_recolours_shadows_and_leaves_paths() {
        let shadow = || {
            let mut record = vec![0u32; SHADOW_SIZE as usize / 4];
            record[0] = 3;
            record[SHADOW_BOUNDS..SHADOW_BOUNDS + 4].copy_from_slice(&[0.0f32, 0.0, 300.0, 200.0].map(f32::to_bits));
            record[SHADOW_RADII..SHADOW_RADII + 4].copy_from_slice(&[8.0f32; 4].map(f32::to_bits));
            record[SHADOW_COLOUR..SHADOW_COLOUR + 4].copy_from_slice(&[0.0f32, 0.0, 0.0, 0.5].map(f32::to_bits));
            record
        };
        let off_shapes = Shapes { radius: None, shadows: Some(Shadows::Off) };
        let mut off = shadow();
        apply_with(off_shapes, &mut off, SHADOW_SIZE, 96.0);
        assert_eq!(f32::from_bits(off[SHADOW_COLOUR + 3]), 0.0);
        let tint = Shapes { radius: Some(Radius::Scale(0.5)), shadows: Some(Shadows::Colour { hsl: [0.5, 1.0, 0.5], alpha: 0.5 }) };
        let mut tinted = shadow();
        apply_with(tint, &mut tinted, SHADOW_SIZE, 96.0);
        assert_eq!(radii(&tinted, SHADOW_COLOUR), [0.5, 1.0, 0.5, 0.25]);
        assert_eq!(radii(&tinted, SHADOW_RADII), [4.0; 4]);
        // A path fill starts with the left edge of its bounds, a float.
        let mut path = shadow();
        path[0] = 12.0f32.to_bits();
        let before = path.clone();
        apply_with(tint, &mut path, SHADOW_SIZE, 96.0);
        assert_eq!(path, before);
        // A glyph: order, padding, bounds, content mask, colour, then its
        // atlas tile's texture index and kind, tile ID and padding.
        let mut glyph = vec![0u32; SHADOW_SIZE as usize / 4];
        glyph[0] = 9;
        glyph[2..6].copy_from_slice(&[10.0f32, 10.0, 7.0, 12.0].map(f32::to_bits));
        glyph[6..10].copy_from_slice(&[0.0f32, 0.0, 800.0, 600.0].map(f32::to_bits));
        glyph[10..14].copy_from_slice(&[0.0f32, 0.0, 1.0, 1.0].map(f32::to_bits));
        glyph[14..18].copy_from_slice(&[1, 0, 417, 1]);
        for word in [0, 2] {
            let mut glyph = glyph.clone();
            glyph[17] = word;
            let before = glyph.clone();
            apply_with(off_shapes, &mut glyph, SHADOW_SIZE, 96.0);
            apply_with(tint, &mut glyph, SHADOW_SIZE, 96.0);
            assert_eq!(glyph, before);
        }
    }

    #[test]
    fn writes_values_as_theme_json_does() {
        assert_eq!(Radius::Scale(0.5).to_json(), serde_json::json!(0.5));
        assert_eq!(Radius::Cap(4.0).to_json(), serde_json::json!("4px"));
        assert_eq!(Shadows::to_json(None), serde_json::json!(true));
        assert_eq!(Shadows::to_json(Some(Shadows::Off)), serde_json::json!(false));
        let red = Shadows::Colour { hsl: [0.0, 1.0, 0.5], alpha: 0.5 };
        assert_eq!(Shadows::to_json(Some(red)), serde_json::json!("#ff000080"));
    }
}
