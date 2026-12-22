//! Draws a surface's commands into its frame with Direct2D, on the overlay
//! thread: shapes antialiased, text with DirectWrite in Phoenix's fonts
//! (grayscale, as the surface is see-through), images from the pixels the
//! plugin gave. The render target is a software DC target bound to each
//! frame's DIB in turn, so nothing depends on the graphics card.

use super::{Command, Font, Picture, Shape, measure::TextStyle};
use std::{collections::HashMap, mem::ManuallyDrop, sync::Arc};
use windows::{
    Win32::{
        Foundation::{D2DERR_RECREATE_TARGET, RECT},
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::HDC,
        },
    },
    core::{BOOL, HSTRING, IUnknown, Interface},
};
use windows_numerics::{Matrix3x2, Vector2};

/// The most text formats kept between frames.
const MOST_FORMATS: usize = 64;

type FormatKey = (Font, u32, u32, bool, u8, u8, bool);

pub(super) struct Painter {
    factory: ID2D1Factory,
    target: ID2D1DCRenderTarget,
    write: IDWriteFactory,
    /// Phoenix's fonts, when they were found.
    fonts: Option<IDWriteFontCollection>,
    bitmaps: HashMap<(u64, u32), (usize, ID2D1Bitmap)>,
    formats: HashMap<FormatKey, IDWriteTextFormat>,
}

fn error(context: &str, error: windows::core::Error) -> String {
    format!("{context}: {error}")
}

fn target(factory: &ID2D1Factory) -> Result<ID2D1DCRenderTarget, String> {
    let properties = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    // SAFETY: a plain factory call with complete properties.
    let target = unsafe { factory.CreateDCRenderTarget(&properties) }.map_err(|e| error("no render target", e))?;
    // SAFETY: plain setters on the new target.
    unsafe {
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
    Ok(target)
}

/// Phoenix's fonts as a DirectWrite collection of their own.
pub(super) fn phoenix_fonts(write: &IDWriteFactory) -> Result<IDWriteFontCollection, String> {
    let faces = super::faces::phoenix();
    if faces.is_empty() {
        return Err("Phoenix's fonts were not found".into());
    }
    // SAFETY: DirectWrite calls on objects this function owns; the loader
    // copies each font's bytes, as it is given no owner to keep them.
    unsafe {
        let factory: IDWriteFactory5 = write.cast().map_err(|e| error("DirectWrite is too old", e))?;
        let loader = factory.CreateInMemoryFontFileLoader().map_err(|e| error("no font loader", e))?;
        factory.RegisterFontFileLoader(&loader).map_err(|e| error("the font loader was refused", e))?;
        let builder = factory.CreateFontSetBuilder().map_err(|e| error("no font set", e))?;
        for face in faces {
            let file = loader
                .CreateInMemoryFontFileReference(&factory, face.bytes.as_ptr().cast(), face.bytes.len() as u32, None::<&IUnknown>)
                .map_err(|e| error("a font was refused", e))?;
            builder.AddFontFile(&file).map_err(|e| error("a font was refused", e))?;
        }
        let set = builder.CreateFontSet().map_err(|e| error("no font set", e))?;
        let collection = factory.CreateFontCollectionFromFontSet(&set).map_err(|e| error("no font collection", e))?;
        collection.cast().map_err(|e| error("no font collection", e))
    }
}

fn family_of(font: Font) -> &'static str {
    match font {
        Font::Text => "gg sans",
        Font::Code => "gg sans mono",
        Font::Headings => "ABC Ginto Discord Nord",
    }
}

/// A format for text in `style`: in Phoenix's family where it is among
/// `fonts`, else in Windows' own.
pub(super) fn text_format(
    write: &IDWriteFactory,
    fonts: Option<&IDWriteFontCollection>,
    style: TextStyle,
) -> Result<IDWriteTextFormat, String> {
    let family = HSTRING::from(family_of(style.font));
    let collection = fonts.filter(|fonts| {
        let (mut index, mut exists) = (0u32, BOOL(0));
        // SAFETY: a lookup in the collection; outputs are locals.
        unsafe { fonts.FindFamilyName(&family, &mut index, &mut exists) }.is_ok() && exists.as_bool()
    });
    let family = if collection.is_some() { family } else { HSTRING::from("Segoe UI") };
    // SAFETY: a DirectWrite call on the caller's objects.
    unsafe {
        write.CreateTextFormat(
            &family,
            collection,
            DWRITE_FONT_WEIGHT(style.weight as i32),
            if style.italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL },
            DWRITE_FONT_STRETCH_NORMAL,
            style.size,
            &HSTRING::from("en-us"),
        )
    }
    .map_err(|e| error("no text format", e))
}

fn rect(area: [f32; 4]) -> D2D_RECT_F {
    D2D_RECT_F { left: area[0], top: area[1], right: area[0] + area[2], bottom: area[1] + area[3] }
}

fn color(colour: [f32; 4]) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: colour[0], g: colour[1], b: colour[2], a: colour[3] }
}

/// `degrees` clockwise about `(x, y)`.
fn rotation(degrees: f32, (x, y): (f32, f32)) -> Matrix3x2 {
    let (sin, cos) = degrees.to_radians().sin_cos();
    Matrix3x2 { M11: cos, M12: sin, M21: -sin, M22: cos, M31: x - x * cos + y * sin, M32: y - x * sin - y * cos }
}

impl Painter {
    pub(super) fn new() -> Result<Self, String> {
        // SAFETY: plain factory calls; each object is owned by the painter.
        unsafe {
            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(|e| error("no Direct2D", e))?;
            let target = target(&factory)?;
            // An isolated factory, so the font loader is the overlay's alone.
            let write: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED).map_err(|e| error("no DirectWrite", e))?;
            let fonts = match phoenix_fonts(&write) {
                Ok(fonts) => Some(fonts),
                Err(why) => {
                    crate::log("overlay", "WARN", &format!("text is drawn in Windows' font: {why}"));
                    None
                }
            };
            Ok(Self { factory, target, write, fonts, bitmaps: HashMap::new(), formats: HashMap::new() })
        }
    }

    /// A text format for `key`, made once.
    fn format(&mut self, key: FormatKey) -> Result<IDWriteTextFormat, String> {
        if let Some(format) = self.formats.get(&key) {
            return Ok(format.clone());
        }
        if self.formats.len() >= MOST_FORMATS {
            self.formats.clear();
        }
        let (font, size, weight, italic, align, valign, wrap) = key;
        let style = TextStyle { font, size: f32::from_bits(size), weight, italic };
        let format = text_format(&self.write, self.fonts.as_ref(), style)?;
        // SAFETY: DirectWrite calls on objects the painter owns.
        unsafe {
            let _ = format.SetTextAlignment(match align {
                1 => DWRITE_TEXT_ALIGNMENT_CENTER,
                2 => DWRITE_TEXT_ALIGNMENT_TRAILING,
                _ => DWRITE_TEXT_ALIGNMENT_LEADING,
            });
            let _ = format.SetParagraphAlignment(match valign {
                1 => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                2 => DWRITE_PARAGRAPH_ALIGNMENT_FAR,
                _ => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            });
            let _ = format.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
            let trimming = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            if let Ok(sign) = self.write.CreateEllipsisTrimmingSign(&format) {
                let _ = format.SetTrimming(&trimming, &sign);
            }
        }
        self.formats.insert(key, format.clone());
        Ok(format)
    }

    /// The bitmap for a plugin's image, made once for each image.
    fn bitmap(&mut self, owner: u64, id: u32, picture: &Arc<Picture>) -> Result<ID2D1Bitmap, String> {
        let identity = Arc::as_ptr(picture) as usize;
        if let Some((made, bitmap)) = self.bitmaps.get(&(owner, id))
            && *made == identity
        {
            return Ok(bitmap.clone());
        }
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        // SAFETY: the pixels are `width * height` premultiplied BGRA words,
        // copied by Direct2D during the call.
        let bitmap = unsafe {
            self.target.CreateBitmap(
                D2D_SIZE_U { width: picture.width, height: picture.height },
                Some(picture.pixels.as_ptr().cast()),
                picture.width * 4,
                &properties,
            )
        }
        .map_err(|e| error("an image could not be made", e))?;
        self.bitmaps.insert((owner, id), (identity, bitmap.clone()));
        Ok(bitmap)
    }

    /// Draws `commands` into the `width` by `height` DIB selected into `dc`,
    /// `scale` pixels to the logical pixel.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint(
        &mut self,
        dc: windows_sys::Win32::Graphics::Gdi::HDC,
        width: i32,
        height: i32,
        scale: f32,
        commands: &[Command],
        owner: u64,
        images: &HashMap<(u64, u32), Arc<Picture>>,
    ) -> Result<(), String> {
        self.bitmaps.retain(|key, _| images.contains_key(key));
        let bounds = RECT { left: 0, top: 0, right: width, bottom: height };
        // SAFETY: the DC holds a DIB of `bounds` for the whole frame.
        unsafe { self.target.BindDC(HDC(dc), &bounds) }.map_err(|e| error("the frame could not be bound", e))?;
        let brush = unsafe { self.target.CreateSolidColorBrush(&color([0.0; 4]), None) }
            .map_err(|e| error("no brush", e))?;
        // SAFETY: drawing calls between BeginDraw and EndDraw on the bound
        // target; every object used lives through the frame.
        unsafe {
            self.target.BeginDraw();
            self.target.SetTransform(&Matrix3x2::identity());
            self.target.Clear(Some(&color([0.0; 4])));
            let scaled = Matrix3x2::scale(scale, scale);
            for command in commands {
                let transform =
                    if command.rotate == 0.0 { scaled } else { rotation(command.rotate, command.centre()) * scaled };
                self.target.SetTransform(&transform);
                brush.SetOpacity(command.opacity);
                if let Err(why) = self.command(command, &brush, owner, images) {
                    crate::log("overlay", "WARN", &format!("a command was not drawn: {why}"));
                }
            }
            match self.target.EndDraw(None, None) {
                Ok(()) => Ok(()),
                Err(failed) => {
                    if failed.code() == D2DERR_RECREATE_TARGET {
                        self.bitmaps.clear();
                        self.target = target(&self.factory)?;
                    }
                    Err(error("the frame was not drawn", failed))
                }
            }
        }
    }

    unsafe fn command(
        &mut self,
        command: &Command,
        brush: &ID2D1SolidColorBrush,
        owner: u64,
        images: &HashMap<(u64, u32), Arc<Picture>>,
    ) -> Result<(), String> {
        let target = self.target.clone();
        // SAFETY: as in `paint`.
        unsafe {
            match &command.shape {
                Shape::Rect { area, radius } => {
                    let rounded = D2D1_ROUNDED_RECT { rect: rect(*area), radiusX: *radius, radiusY: *radius };
                    if let Some(fill) = command.fill {
                        brush.SetColor(&color(fill));
                        if *radius > 0.0 {
                            target.FillRoundedRectangle(&rounded, brush);
                        } else {
                            target.FillRectangle(&rounded.rect, brush);
                        }
                    }
                    if let Some(stroke) = command.stroke {
                        brush.SetColor(&color(stroke));
                        if *radius > 0.0 {
                            target.DrawRoundedRectangle(&rounded, brush, command.width, None::<&ID2D1StrokeStyle>);
                        } else {
                            target.DrawRectangle(&rounded.rect, brush, command.width, None::<&ID2D1StrokeStyle>);
                        }
                    }
                }
                Shape::Ellipse { centre, radii } => {
                    let ellipse = D2D1_ELLIPSE {
                        point: Vector2 { X: centre[0], Y: centre[1] },
                        radiusX: radii[0],
                        radiusY: radii[1],
                    };
                    if let Some(fill) = command.fill {
                        brush.SetColor(&color(fill));
                        target.FillEllipse(&ellipse, brush);
                    }
                    if let Some(stroke) = command.stroke {
                        brush.SetColor(&color(stroke));
                        target.DrawEllipse(&ellipse, brush, command.width, None::<&ID2D1StrokeStyle>);
                    }
                }
                Shape::Line { from, to } => {
                    if let Some(stroke) = command.stroke {
                        brush.SetColor(&color(stroke));
                        target.DrawLine(
                            Vector2 { X: from[0], Y: from[1] },
                            Vector2 { X: to[0], Y: to[1] },
                            brush,
                            command.width,
                            None::<&ID2D1StrokeStyle>,
                        );
                    }
                }
                Shape::Text { text, area, size, weight, italic, align, valign, wrap, font } => {
                    let format = self.format((*font, size.to_bits(), *weight, *italic, *align, *valign, *wrap))?;
                    let wide: Vec<u16> = text.encode_utf16().collect();
                    let layout = self
                        .write
                        .CreateTextLayout(&wide, &format, area[2], area[3])
                        .map_err(|e| error("no text layout", e))?;
                    brush.SetColor(&color(command.fill.unwrap_or([1.0; 4])));
                    target.DrawTextLayout(
                        Vector2 { X: area[0], Y: area[1] },
                        &layout,
                        brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
                Shape::Image { id, area, source, radius } => {
                    // An image taken back draws nothing.
                    let Some(picture) = images.get(&(owner, *id)) else { return Ok(()) };
                    let bitmap = self.bitmap(owner, *id, picture)?;
                    let target_rect = rect(*area);
                    let source = source.map(|source| {
                        let (width, height) = (picture.width as f32, picture.height as f32);
                        D2D_RECT_F {
                            left: source[0].min(width),
                            top: source[1].min(height),
                            right: (source[0] + source[2]).min(width),
                            bottom: (source[1] + source[3]).min(height),
                        }
                    });
                    let masked = *radius > 0.0;
                    if masked {
                        let rounded = D2D1_ROUNDED_RECT { rect: target_rect, radiusX: *radius, radiusY: *radius };
                        let geometry = self
                            .factory
                            .CreateRoundedRectangleGeometry(&rounded)
                            .map_err(|e| error("no mask", e))?;
                        let geometry: ID2D1Geometry = geometry.cast().map_err(|e| error("no mask", e))?;
                        let infinite = D2D_RECT_F { left: -f32::MAX, top: -f32::MAX, right: f32::MAX, bottom: f32::MAX };
                        let parameters = D2D1_LAYER_PARAMETERS {
                            contentBounds: infinite,
                            geometricMask: ManuallyDrop::new(Some(geometry)),
                            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                            maskTransform: Matrix3x2::identity(),
                            opacity: 1.0,
                            opacityBrush: ManuallyDrop::new(None),
                            layerOptions: D2D1_LAYER_OPTIONS_NONE,
                        };
                        target.PushLayer(&parameters, None::<&ID2D1Layer>);
                        target.DrawBitmap(
                            &bitmap,
                            Some(&target_rect),
                            command.opacity,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            source.as_ref().map(|source| source as *const D2D_RECT_F),
                        );
                        target.PopLayer();
                        drop(ManuallyDrop::into_inner(parameters.geometricMask));
                    } else {
                        target.DrawBitmap(
                            &bitmap,
                            Some(&target_rect),
                            command.opacity,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            source.as_ref().map(|source| source as *const D2D_RECT_F),
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_turns_about_the_centre() {
        let turn = rotation(90.0, (10.0, 10.0));
        // (20, 10), to the right of the centre, goes below it.
        let (x, y) = (20.0 * turn.M11 + 10.0 * turn.M21 + turn.M31, 20.0 * turn.M12 + 10.0 * turn.M22 + turn.M32);
        assert!((x - 10.0).abs() < 1e-4 && (y - 20.0).abs() < 1e-4, "({x}, {y})");
    }
}
