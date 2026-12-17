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
//! the same inline and rounds; it is scaled after it. Since 2.0.101652 it
//! calls `text_style` instead, and gets the scaled style from there.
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

/// Whether `function` is `Window::line_height` calling `text_style` rather
/// than building the style inline, as since 2.0.101652: it passes its
/// window (`rcx`) on in `rdx`, has the style written to its frame, reads
/// the style's line height tag there to tell a fraction of the font size,
/// and multiplies. The style it reads is then scaled already.
fn calls_text_style(image: &Image, function: usize, text_style: usize, font_size: usize) -> bool {
    let Some(body) = code::function(image, function) else { return false };
    // Small: the style, the rem size and the product.
    if body.len() > 80 || !body.iter().any(|instruction| instruction.mnemonic() == Mnemonic::Mulss) {
        return false;
    }
    let calls = code::calls(&body);
    let Some(call) = calls.iter().find(|call| call.target == text_style) else { return false };
    let code::Value::Frame(Register::RSP, out) = call.args[0] else { return false };
    let Some(index) = body.iter().position(|instruction| instruction.ip() as usize == call.at) else { return false };
    if code::argument_in(&body, index, Register::RDX) != Some(Register::RCX) {
        return false;
    }
    // `mov r32, [rsp + out + font_size + 8]` (the line height's tag), then
    // soon after `cmp r32, FRACTION`.
    let tag = out + font_size as i64 + 8;
    let after = &body[index + 1..];
    after.iter().enumerate().any(|(at, load)| {
        load.code() == Code::Mov_r32_rm32
            && load.op1_kind() == OpKind::Memory
            && load.memory_base() == Register::RSP
            && load.memory_index() == Register::None
            && load.memory_displacement64() as i64 == tag
            && after[at + 1..].iter().take(3).any(|compare| {
                compare.mnemonic() == Mnemonic::Cmp
                    && compare.op0_kind() == OpKind::Register
                    && compare.op0_register() == load.op0_register()
                    && matches!(compare.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32)
                    && compare.immediate(1) == u64::from(FRACTION)
            })
    })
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
    let text_style = pick(Register::RDX, false, "Window::text_style");
    // Until 2.0.101321 `line_height` builds the style inline; since
    // 2.0.101652 it calls `text_style`.
    let line_height = match (&text_style, pick(Register::RCX, true, "Window::line_height")) {
        (Ok(style), Err(why)) if why.starts_with("this Phoenix build has no known") => {
            let font_size = shapes.iter().find(|(function, _)| function == style).map(|(_, shape)| shape.font_size);
            let mut callers: Vec<usize> = image
                .call_references(&[*style])
                .into_iter()
                .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
                .collect();
            callers.sort_unstable();
            callers.dedup();
            callers.retain(|&caller| font_size.is_some_and(|font_size| calls_text_style(image, caller, *style, font_size)));
            match callers[..] {
                [one] => Ok(one),
                [] => Err(why),
                _ => Err(format!("Window::line_height: {} candidates", callers.len())),
            }
        }
        (_, line_height) => line_height,
    };
    vec![text_style, line_height]
}

/// How `Window::line_height` reads the text style.
enum LineHeight {
    /// It builds the style inline, so it is scaled on its own.
    Inline,
    /// It calls `text_style`, whose style is scaled already.
    CallsTextStyle,
}

fn check_sites(image: &Image, sites: &[usize]) -> Result<(Shape, LineHeight), String> {
    let style = shape(image, sites[0]).ok_or("Window::text_style changed")?;
    if style.window != Register::RDX || style.multiplies {
        return Err("Window::text_style changed".into());
    }
    if style.font_size + 16 > STYLE_SIZE as usize {
        return Err("TextStyle's font size moved".into());
    }
    if calls_text_style(image, sites[1], sites[0], style.font_size) {
        return Ok((style, LineHeight::CallsTextStyle));
    }
    let line = shape(image, sites[1]).ok_or("Window::line_height changed")?;
    if line.window != Register::RCX || !line.multiplies {
        return Err("Window::line_height changed".into());
    }
    if style.font_size != line.font_size {
        return Err("TextStyle's font size moved".into());
    }
    Ok((style, LineHeight::Inline))
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    check_sites(image, sites).map(drop)
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let (style, line_height) = check_sites(image, sites)?;
    FONT_SIZE.store(style.font_size, Ordering::Release);
    // SAFETY: the caller guarantees no thread runs either function; the
    // detours have their signatures.
    unsafe {
        let style = protoncord_hook::hook(image, sites[0], protoncord_hook::detour!(text_style_detour, 2))?;
        let _ = TEXT_STYLE.set(std::mem::transmute::<usize, unsafe extern "C" fn(*mut u8, *const u8) -> *mut u8>(style));
        // A `line_height` that calls `text_style` gets the scaled style;
        // scaling its result again would scale twice.
        if let LineHeight::Inline = line_height {
            let line = protoncord_hook::hook(image, sites[1], protoncord_hook::detour!(line_height_detour, 1))?;
            let _ = LINE_HEIGHT.set(std::mem::transmute::<usize, unsafe extern "C" fn(*const u8) -> f32>(line));
        }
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
    /// build on disk and in a candidate build (`PROTONCORD_PHOENIX`); other
    /// x64 targets are reported.
    #[test]
    fn finds_both_functions_on_every_x64_build() {
        let candidate = std::env::var_os("PROTONCORD_PHOENIX").map(|path| ("win-x64".to_owned(), path.into()));
        for (target, path) in protoncord_hook::builds::all().into_iter().chain(candidate) {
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
