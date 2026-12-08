//! A theme's `text-size`: one scale for all of Phoenix's text, on top of
//! Phoenix's own zoom and chat font scaling.
//!
//! GPUI works out the text style of whatever it lays out from the window's
//! stack of text style refinements: `Window::text_style(&self) ->
//! TextStyle` starts from `TextStyle::default()` and refines it with each.
//! Text elements take their font size and line height from it, so scaling
//! the font size it returns, and the line height where that is absolute
//! rather than a fraction of the font size, grows the text and the lines
//! it is laid out in together. `Window::line_height(&self) -> Pixels` does
//! the same inline and rounds; it is scaled after it.
//!
//! Both are found by what they build: they load `.SystemUIFont` (the
//! default family), store the default font size and line height (`Rems(1)`
//! and the fraction 1.618) from one 16-byte constant, refine in a loop over
//! 0xD0-byte refinements and copy the 0xC8-byte style. `text_style` takes
//! the window in `rdx` and returns the style; `line_height` takes it in
//! `rcx` and multiplies.

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::Image;
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, AtomicUsize, Ordering},
};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Text size",
    sites: &["text_style", "line_height"],
    find,
    check,
    install,
};

const FAMILY: &[u8] = b".SystemUIFont";
/// `TextStyle::default()`'s font size, `Rems(1.0)`, then its line height,
/// `Fraction(1.618034)`: an `AbsoluteLength` and a `DefiniteLength`, each a
/// tag and an `f32`.
const DEFAULTS: [u8; 16] = [1, 0, 0, 0, 0, 0, 0x80, 0x3f, 2, 0, 0, 0, 0xbd, 0x1b, 0xcf, 0x3f];
const STYLE_SIZE: u64 = 0xC8;
const REFINEMENT_SIZE: u64 = 0xD0;
/// `DefiniteLength`'s tag for a fraction of the font size.
const FRACTION: u32 = 2;

/// The scale, as `f32` bits; 1 leaves Phoenix's text as it is.
static SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);
/// Where the font size is in a `TextStyle`; the line height follows it.
static FONT_SIZE: AtomicUsize = AtomicUsize::new(0);
static TEXT_STYLE: OnceLock<unsafe extern "C" fn(*mut u8, *const u8) -> *mut u8> = OnceLock::new();
static LINE_HEIGHT: OnceLock<unsafe extern "C" fn(*const u8) -> f32> = OnceLock::new();

/// The least and greatest scale a theme or plugin may set.
pub(crate) const RANGE: std::ops::RangeInclusive<f32> = 0.5..=2.0;

/// Sets the scale from the next frame. Returns whether it changed.
pub(crate) fn set(scale: f32) -> bool {
    let scale = if scale.is_finite() { scale.clamp(*RANGE.start(), *RANGE.end()) } else { 1.0 };
    SCALE.swap(scale.to_bits(), Ordering::AcqRel) != scale.to_bits()
}

fn scale() -> f32 {
    f32::from_bits(SCALE.load(Ordering::Acquire))
}

/// What a candidate function is, from its code.
struct Shape {
    /// Where the font size is stored in the style it builds.
    font_size: usize,
    /// The argument register the window comes in.
    window: Register,
    /// Whether it multiplies: `line_height` does, `text_style` does not.
    multiplies: bool,
}

/// Reads a function's shape, if it builds a default `TextStyle` and refines
/// it in a loop.
fn shape(image: &Image, function: usize) -> Option<Shape> {
    let body = code::function(image, function)?;
    // The defaults: `movaps xmm, [rip + DEFAULTS]`, then stored in the frame.
    let load = body.iter().position(|instruction| {
        matches!(instruction.code(), Code::Movaps_xmm_xmmm128 | Code::Movups_xmm_xmmm128)
            && instruction.is_ip_rel_memory_operand()
            && image.read(instruction.ip_rel_memory_address() as usize, 16) == Some(&DEFAULTS[..])
    })?;
    let register = body[load].op0_register();
    let store = body[load + 1..].iter().find(|instruction| {
        matches!(instruction.code(), Code::Movups_xmmm128_xmm | Code::Movaps_xmmm128_xmm)
            && instruction.op1_register() == register
            && instruction.memory_base() == Register::RBP
    })?;
    // The style is copied whole, from the frame, by a call given its size.
    let calls = code::calls(&body);
    let copy = calls.iter().find(|call| call.args[2] == code::Value::Immediate(STYLE_SIZE))?;
    let code::Value::Frame(Register::RBP, base) = copy.args[1] else { return None };
    let font_size = usize::try_from(store.memory_displacement64() as i64 - base).ok()?;
    // The refinements: `imul r, rax, 0xD0` on a length read through the
    // window.
    let length = body.iter().enumerate().find_map(|(index, instruction)| {
        (instruction.mnemonic() == Mnemonic::Imul
            && instruction.op_count() == 3
            && instruction.immediate(2) == REFINEMENT_SIZE)
            .then(|| loaded_field(&body, index, instruction.op1_register()))
            .flatten()
    })?;
    let window = [Register::RCX, Register::RDX]
        .into_iter()
        .find(|&register| code::argument_fields(&body, register).contains(&length))?;
    let multiplies = body.iter().any(|instruction| instruction.mnemonic() == Mnemonic::Mulss);
    Some(Shape { font_size, window, multiplies })
}

/// The displacement of the `mov register, [base + disp]` last writing
/// `register` before `body[index]`.
fn loaded_field(body: &[Instruction], index: usize, register: Register) -> Option<usize> {
    let at = code::last_write(body, index, register)?;
    let instruction = &body[at];
    (instruction.mnemonic() == Mnemonic::Mov && instruction.op1_kind() == OpKind::Memory)
        .then(|| usize::try_from(instruction.memory_displacement64() as i64).ok())
        .flatten()
}

fn find(image: &Image) -> Vec<Site> {
    let strings = image.find_data(FAMILY);
    let mut functions: Vec<usize> = image
        .lea_references(&strings)
        .into_iter()
        .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    let shapes: Vec<(usize, Shape)> =
        functions.into_iter().filter_map(|function| Some((function, shape(image, function)?))).collect();
    let pick = |window: Register, multiplies: bool, what: &str| -> Site {
        let found: Vec<usize> = shapes
            .iter()
            .filter(|(_, shape)| shape.window == window && shape.multiplies == multiplies)
            .map(|&(function, _)| function)
            .collect();
        match found[..] {
            [one] => Ok(one),
            [] => Err(format!("this Phoenix build has no known {what}")),
            _ => Err(format!("{what}: {} candidates", found.len())),
        }
    };
    vec![
        pick(Register::RDX, false, "Window::text_style"),
        pick(Register::RCX, true, "Window::line_height"),
    ]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    let style = shape(image, sites[0]).ok_or("Window::text_style changed")?;
    let line = shape(image, sites[1]).ok_or("Window::line_height changed")?;
    if style.window != Register::RDX || style.multiplies || line.window != Register::RCX || !line.multiplies {
        return Err("Window::text_style or line_height changed".into());
    }
    if style.font_size != line.font_size || style.font_size + 16 > STYLE_SIZE as usize {
        return Err("TextStyle's font size moved".into());
    }
    Ok(())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let font_size = shape(image, sites[0]).ok_or("Window::text_style changed")?.font_size;
    FONT_SIZE.store(font_size, Ordering::Release);
    // SAFETY: the caller guarantees no thread runs either function; the
    // detours have their signatures.
    unsafe {
        let style = protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(text_style_detour, 2))?;
        let _ = TEXT_STYLE.set(std::mem::transmute::<usize, unsafe extern "C" fn(*mut u8, *const u8) -> *mut u8>(style));
        let line = protoncord_hook::hook(image, sites[1], protoncord_hook::detour!(line_height_detour, 1))?;
        let _ = LINE_HEIGHT.set(std::mem::transmute::<usize, unsafe extern "C" fn(*const u8) -> f32>(line));
    }
    Ok(())
}

/// Scales a style's font size, and its line height unless that is a
/// fraction of the font size. `style` holds the font size's tag and value,
/// then the line height's.
fn scale_style(style: &mut [u32; 4], scale: f32) {
    let grow = |bits: u32| {
        let value = f32::from_bits(bits) * scale;
        if value.is_finite() { value.to_bits() } else { bits }
    };
    style[1] = grow(style[1]);
    if style[2] != FRACTION {
        style[3] = grow(style[3]);
    }
}

unsafe extern "C" fn text_style_detour(out: *mut u8, window: *const u8) -> *mut u8 {
    // SAFETY: installed only after the original was kept.
    let original = unsafe { TEXT_STYLE.get().unwrap_unchecked() };
    // SAFETY: Phoenix's own arguments.
    let style = unsafe { original(out, window) };
    let scale = scale();
    if scale != 1.0 && !style.is_null() {
        // SAFETY: the style was just written, and the font size and line
        // height are 16 bytes inside it.
        unsafe {
            let fields = style.add(FONT_SIZE.load(Ordering::Acquire)).cast::<[u32; 4]>();
            let mut values = fields.read_unaligned();
            scale_style(&mut values, scale);
            fields.write_unaligned(values);
        }
    }
    style
}

unsafe extern "C" fn line_height_detour(window: *const u8) -> f32 {
    // SAFETY: installed only after the original was kept.
    let original = unsafe { LINE_HEIGHT.get().unwrap_unchecked() };
    // SAFETY: Phoenix's own argument.
    let height = unsafe { original(window) };
    let scale = scale();
    // Phoenix rounds the height it returns.
    if scale != 1.0 && height.is_finite() { (height * scale).round() } else { height }
}

/// Whether text can be scaled in this Phoenix build, or why not.
pub(crate) fn status() -> Result<(), String> {
    crate::tweaks::status(TWEAK.title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_the_font_size_and_an_absolute_line_height() {
        let mut fraction = [1, 1.0f32.to_bits(), FRACTION, 1.618f32.to_bits()];
        scale_style(&mut fraction, 1.5);
        assert_eq!(f32::from_bits(fraction[1]), 1.5);
        assert_eq!(f32::from_bits(fraction[3]), 1.618);
        let mut pixels = [0, 16.0f32.to_bits(), 0, 20.0f32.to_bits()];
        scale_style(&mut pixels, 1.25);
        assert_eq!([f32::from_bits(pixels[1]), f32::from_bits(pixels[3])], [20.0, 25.0]);
        assert_eq!(pixels[0], 0);
    }

    #[test]
    fn keeps_the_scale_in_range() {
        assert!(set(3.0));
        assert_eq!(scale(), 2.0);
        assert!(set(f32::NAN));
        assert_eq!(scale(), 1.0);
        assert!(!set(1.0));
    }

    /// The sites must be found and pass their checks in the Windows x64
    /// build on disk; other x64 targets are reported.
    #[test]
    fn finds_both_functions_on_every_x64_build() {
        for (target, path) in protoncord_hook::builds::all() {
            if !target.ends_with("x64") {
                continue;
            }
            let image = Image::open(&path, None).unwrap_or_else(|error| panic!("{target}: {error}"));
            let found = find(&image);
            let planned = found.iter().cloned().collect::<Result<Vec<usize>, String>>().and_then(|sites| {
                check(&image, &sites)?;
                Ok(sites)
            });
            eprintln!("{target}: {planned:x?}");
            assert!(target != "win-x64" || planned.is_ok(), "{target}: {planned:?}");
        }
    }
}
