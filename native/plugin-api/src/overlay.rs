//! `protoncord.overlay`: surfaces a plugin draws on over Phoenix's window.
//!
//! A surface is a window of the host's, owned by Phoenix's main window: it
//! moves, hides and closes with it and stays above it. A plugin places it
//! against Phoenix's window or the mouse, says whether it takes clicks or
//! keys, and hands the host what to draw as JSON: rectangles, rounded
//! rectangles, ellipses, lines, text in Phoenix's own font, and images the
//! plugin gave the host. Clicks and keys on it come back as events.

use super::*;

pub const OVERLAY_INTERFACE_NAME: &str = "protoncord.overlay";
pub const OVERLAY_INTERFACE_VERSION: u32 = 1;
/// The most surfaces a plugin may have at once.
pub const MAX_OVERLAY_SURFACES: usize = 8;
/// The longest surface name, in bytes.
pub const MAX_OVERLAY_NAME: usize = 64;
/// The widest or tallest a surface may be, in Phoenix's logical pixels.
pub const MAX_OVERLAY_SIDE: u32 = 4096;
/// The largest drawing, in bytes of JSON.
pub const MAX_OVERLAY_DRAWING: usize = 256 * 1024;
/// The most commands in one drawing.
pub const MAX_OVERLAY_COMMANDS: usize = 2048;
/// The longest text one command draws, in bytes.
pub const MAX_OVERLAY_TEXT: usize = 4000;
/// The most images a plugin may have given the host at once.
pub const MAX_OVERLAY_IMAGES: usize = 64;
/// The largest image a plugin may give, encoded or as RGBA, in bytes.
pub const MAX_OVERLAY_IMAGE_BYTES: usize = 16 << 20;
/// The most pixels one image may have, and the widest or tallest it may be.
pub const MAX_OVERLAY_IMAGE_PIXELS: u32 = 4 << 20;
pub const MAX_OVERLAY_IMAGE_SIDE: u32 = 4096;
/// The most memory a plugin's images may take once decoded, in bytes.
pub const MAX_OVERLAY_IMAGE_MEMORY: usize = 64 << 20;
/// The most times a second a surface is drawn; drawings in between are
/// merged into the next.
pub const MAX_OVERLAY_FRAMES: u32 = 60;

/// Events: `(user, kind, surface, json)`, on a host thread of the plugin's
/// own, in order. Points are in the surface's logical pixels.
///
/// A press of a mouse button on a surface that takes clicks:
/// `{"x", "y", "button"}`, the button `"left"`, `"right"` or `"middle"`.
pub const OVERLAY_EVENT_CLICK: u32 = 1;
/// The mouse moved over a surface that takes clicks: `{"x", "y"}`, at
/// most 30 a second.
pub const OVERLAY_EVENT_MOVE: u32 = 2;
/// The mouse left a surface that takes clicks: `{}`.
pub const OVERLAY_EVENT_LEAVE: u32 = 3;
/// The wheel turned over a surface that takes clicks: `{"x", "y",
/// "delta"}`, 120 a notch, up positive.
pub const OVERLAY_EVENT_WHEEL: u32 = 4;
/// A key pressed on a surface that takes keys: `{"key", "ctrl", "shift",
/// "alt"}`. Keys are named as in `protoncord.shortcuts` (`"Enter"`,
/// `"Escape"`, `"Up"`, `"Tab"`, `"Backspace"`, `"A"`, `"F5"`, ...).
pub const OVERLAY_EVENT_KEY: u32 = 5;
/// Text typed on a surface that takes keys: `{"text"}`.
pub const OVERLAY_EVENT_TEXT: u32 = 6;
/// A surface that takes keys no longer has the keyboard, as the user
/// clicked elsewhere: `{}`. The surface stays until the plugin hides it.
pub const OVERLAY_EVENT_BLUR: u32 = 7;

/// `(user, kind, surface, json)`: an `OVERLAY_EVENT_*`.
pub type OverlayEventFn = unsafe extern "C" fn(*mut c_void, u32, PcStr, PcStr);
/// `(context, surface, placement)`: shows a surface or places it again.
pub type OverlayShowFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr) -> Status;
/// `(context, surface, drawing)`: what the surface shows from now on.
pub type OverlayDrawFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr) -> Status;
/// `(context, surface)`: removes a surface.
pub type OverlayHideFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
/// `(context, bytes, width, height, id)`: gives the host an image.
pub type OverlayAddImageFn = unsafe extern "C" fn(*mut c_void, PcBytes, u32, u32, *mut u32) -> Status;
/// `(context, id)`: takes an image back.
pub type OverlayRemoveImageFn = unsafe extern "C" fn(*mut c_void, u32) -> Status;
pub type OverlaySetHandlerFn = unsafe extern "C" fn(*mut c_void, Option<OverlayEventFn>, *mut c_void) -> Status;
/// `(context, sink)`: Phoenix's window as JSON.
pub type OverlayWindowFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;

#[repr(C)]
pub struct OverlayApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Shows the surface named `surface` (1 to `MAX_OVERLAY_NAME` printable
    /// ASCII characters), or places one already shown again, as the JSON
    /// `placement` says. `CONFLICT` past `MAX_OVERLAY_SURFACES`.
    pub show: OverlayShowFn,
    /// Replaces what a shown surface draws with the JSON array `drawing`.
    /// `NOT_FOUND` for a surface that is not shown.
    pub draw: OverlayDrawFn,
    /// Removes a surface; unloading removes them all.
    pub hide: OverlayHideFn,
    /// Gives the host an image to draw: PNG or JPEG bytes with a width and
    /// height of 0, or `width * height` pixels of RGBA, four bytes each,
    /// not premultiplied. Writes its ID, which drawings name it by.
    pub add_image: OverlayAddImageFn,
    /// Takes an image back; drawings that name it draw nothing there.
    pub remove_image: OverlayRemoveImageFn,
    /// Sets, or with `None` removes, the handler told of `OVERLAY_EVENT_*`.
    pub set_handler: OverlaySetHandlerFn,
    /// Phoenix's window: `{"width", "height", "scale", "front", "cursor"}`,
    /// its inside in logical pixels, its display's scaling, whether it is
    /// the window in front, and where the mouse last was over it
    /// (`{"x", "y"}`), or `null` when it is not over it.
    pub window: OverlayWindowFn,
}

/// What a surface's placement is measured from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// The inside of Phoenix's window.
    Window,
    /// Where the mouse last was over Phoenix's window.
    Cursor,
}

/// A point of a rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Spot {
    pub fn name(self) -> &'static str {
        match self {
            Spot::TopLeft => "top-left",
            Spot::Top => "top",
            Spot::TopRight => "top-right",
            Spot::Left => "left",
            Spot::Center => "center",
            Spot::Right => "right",
            Spot::BottomLeft => "bottom-left",
            Spot::Bottom => "bottom",
            Spot::BottomRight => "bottom-right",
        }
    }
}

/// What a surface takes from the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// Nothing: clicks go through it to Phoenix.
    None,
    /// Clicks, the wheel and the mouse moving over it. It never takes the
    /// keyboard from Phoenix.
    Clicks,
    /// Clicks and keys: it takes the keyboard when shown.
    Keyboard,
}

/// Where a surface is and how big. With [`Anchor::Window`], the surface's
/// `at` point is put on the same point of Phoenix's window, moved by `x`
/// and `y`; with [`Anchor::Cursor`] it is put on the mouse. A width or
/// height of 0 is the window's. A surface is kept inside Phoenix's window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub anchor: Anchor,
    pub at: Spot,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub input: Input,
}

impl Placement {
    /// A surface of `width` by `height` at the `at` point of the window.
    pub fn window(at: Spot, width: f32, height: f32) -> Self {
        Self { anchor: Anchor::Window, at, x: 0.0, y: 0.0, width, height, input: Input::None }
    }

    /// A surface the size of the whole window.
    pub fn whole_window() -> Self {
        Self::window(Spot::TopLeft, 0.0, 0.0)
    }

    /// A surface of `width` by `height` whose `at` point is on the mouse.
    pub fn cursor(at: Spot, width: f32, height: f32) -> Self {
        Self { anchor: Anchor::Cursor, at, x: 0.0, y: 0.0, width, height, input: Input::None }
    }

    pub fn offset(mut self, x: f32, y: f32) -> Self {
        (self.x, self.y) = (x, y);
        self
    }

    pub fn input(mut self, input: Input) -> Self {
        self.input = input;
        self
    }

    pub fn json(&self) -> String {
        format!(
            r#"{{"anchor":"{}","at":"{}","x":{},"y":{},"width":{},"height":{},"input":"{}"}}"#,
            match self.anchor {
                Anchor::Window => "window",
                Anchor::Cursor => "cursor",
            },
            self.at.name(),
            number(self.x),
            number(self.y),
            number(self.width),
            number(self.height),
            match self.input {
                Input::None => "none",
                Input::Clicks => "clicks",
                Input::Keyboard => "keyboard",
            }
        )
    }
}

/// A number as JSON: at most two decimals, and 0 for what is not a number.
fn number(value: f32) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let rounded = (value * 100.0).round() / 100.0;
    if rounded.fract() == 0.0 { format!("{}", rounded as i64) } else { format!("{rounded}") }
}

/// What a surface draws, built command by command. Each command is drawn
/// over the ones before it; coordinates are the surface's logical pixels
/// from its top left. Colours are `#rgb`, `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drawing {
    commands: Vec<String>,
}

/// How a line of text sits in its box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

impl Align {
    fn name(self) -> &'static str {
        match self {
            Align::Start => "start",
            Align::Center => "center",
            Align::End => "end",
        }
    }
}

/// Text drawn in a box, in Phoenix's font.
#[derive(Clone, Debug, PartialEq)]
pub struct Text<'a> {
    pub text: &'a str,
    pub area: [f32; 4],
    pub color: &'a str,
    pub size: f32,
    /// 100 to 900; 400 is regular, 600 Phoenix's semibold.
    pub weight: u32,
    pub align: Align,
    pub valign: Align,
    /// Whether it wraps onto more lines; text that does not fit ends in an
    /// ellipsis either way.
    pub wrap: bool,
    /// `"text"`, `"code"` or `"headings"`: Phoenix's three fonts.
    pub font: &'a str,
}

impl<'a> Text<'a> {
    pub fn new(text: &'a str, x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            text,
            area: [x, y, width, height],
            color: "#dbdee1",
            size: 14.0,
            weight: 400,
            align: Align::Start,
            valign: Align::Start,
            wrap: false,
            font: "text",
        }
    }

    pub fn color(mut self, color: &'a str) -> Self {
        self.color = color;
        self
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn weight(mut self, weight: u32) -> Self {
        self.weight = weight;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    pub fn valign(mut self, valign: Align) -> Self {
        self.valign = valign;
        self
    }

    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    pub fn font(mut self, font: &'a str) -> Self {
        self.font = font;
        self
    }
}

fn area(values: [f32; 4]) -> String {
    format!("[{},{},{},{}]", number(values[0]), number(values[1]), number(values[2]), number(values[3]))
}

impl Drawing {
    pub fn new() -> Self {
        Self::default()
    }

    /// A filled rectangle with corners of `radius`.
    pub fn rect(&mut self, x: f32, y: f32, width: f32, height: f32, radius: f32, fill: &str) -> &mut Self {
        self.commands.push(format!(
            r#"{{"rect":{},"radius":{},"fill":{}}}"#,
            area([x, y, width, height]),
            number(radius),
            crate::chat::json_string(fill)
        ));
        self
    }

    /// A rectangle's outline, `width` wide, with corners of `radius`.
    pub fn outline(&mut self, area_: [f32; 4], radius: f32, stroke: &str, width: f32) -> &mut Self {
        self.commands.push(format!(
            r#"{{"rect":{},"radius":{},"stroke":{},"width":{}}}"#,
            area(area_),
            number(radius),
            crate::chat::json_string(stroke),
            number(width)
        ));
        self
    }

    /// A filled ellipse about `(x, y)`.
    pub fn ellipse(&mut self, x: f32, y: f32, rx: f32, ry: f32, fill: &str) -> &mut Self {
        self.commands.push(format!(
            r#"{{"ellipse":[{},{},{},{}],"fill":{}}}"#,
            number(x),
            number(y),
            number(rx),
            number(ry),
            crate::chat::json_string(fill)
        ));
        self
    }

    /// A line `width` wide.
    pub fn line(&mut self, from: (f32, f32), to: (f32, f32), stroke: &str, width: f32) -> &mut Self {
        self.commands.push(format!(
            r#"{{"line":[{},{},{},{}],"stroke":{},"width":{}}}"#,
            number(from.0),
            number(from.1),
            number(to.0),
            number(to.1),
            crate::chat::json_string(stroke),
            number(width)
        ));
        self
    }

    /// Text in a box.
    pub fn text(&mut self, text: Text<'_>) -> &mut Self {
        self.commands.push(format!(
            r#"{{"text":{},"box":{},"color":{},"size":{},"weight":{},"align":"{}","valign":"{}","wrap":{},"font":{}}}"#,
            crate::chat::json_string(text.text),
            area(text.area),
            crate::chat::json_string(text.color),
            number(text.size),
            text.weight,
            text.align.name(),
            text.valign.name(),
            text.wrap,
            crate::chat::json_string(text.font)
        ));
        self
    }

    /// An image the host was given, stretched over a box.
    pub fn image(&mut self, id: u32, x: f32, y: f32, width: f32, height: f32) -> &mut Self {
        self.commands.push(format!(r#"{{"image":{id},"box":{}}}"#, area([x, y, width, height])));
        self
    }

    /// Part of an image, `source` in the image's pixels, over a box.
    pub fn image_part(&mut self, id: u32, target: [f32; 4], source: [f32; 4]) -> &mut Self {
        self.commands.push(format!(r#"{{"image":{id},"box":{},"source":{}}}"#, area(target), area(source)));
        self
    }

    /// Turns the last command `degrees` clockwise about its box's centre.
    pub fn rotate(&mut self, degrees: f32) -> &mut Self {
        self.with("rotate", &number(degrees))
    }

    /// Draws the last command at `opacity`, 0 to 1.
    pub fn opacity(&mut self, opacity: f32) -> &mut Self {
        self.with("opacity", &number(opacity))
    }

    /// Rounds the last command's corners (an image's too) by `radius`.
    pub fn radius(&mut self, radius: f32) -> &mut Self {
        self.with("radius", &number(radius))
    }

    /// Adds `"key": value` (`value` already JSON) to the last command.
    pub fn with(&mut self, key: &str, value: &str) -> &mut Self {
        if let Some(last) = self.commands.last_mut()
            && last.ends_with('}')
        {
            last.pop();
            last.push_str(&format!(",{}:{value}}}", crate::chat::json_string(key)));
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn json(&self) -> String {
        format!("[{}]", self.commands.join(","))
    }
}

/// An event on one of the plugin's surfaces.
#[derive(Clone, Copy, Debug)]
pub struct OverlayEvent<'a> {
    /// An `OVERLAY_EVENT_*`.
    pub kind: u32,
    /// The surface's name.
    pub surface: &'a str,
    pub json: &'a str,
}

impl OverlayEvent<'_> {
    /// Where it happened, for clicks, moves and the wheel.
    pub fn point(&self) -> Option<(f32, f32)> {
        Some((json_number(self.json, "x")? as f32, json_number(self.json, "y")? as f32))
    }

    /// A click's button, a key's name or typed text.
    pub fn text(&self, key: &str) -> Option<String> {
        json_text(self.json, key)
    }

    /// A key's name, for `OVERLAY_EVENT_KEY`.
    pub fn key(&self) -> Option<String> {
        self.text("key")
    }

    /// Whether a modifier was held, for `OVERLAY_EVENT_KEY`.
    pub fn held(&self, modifier: &str) -> bool {
        json_value(self.json, modifier).is_some_and(|value| value.starts_with("true"))
    }

    /// The wheel's turn, 120 a notch, up positive.
    pub fn delta(&self) -> i32 {
        json_number(self.json, "delta").unwrap_or(0.0) as i32
    }
}

/// Phoenix's window, as [`Overlay::window`] tells it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowInfo {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub front: bool,
    pub cursor: Option<(f32, f32)>,
}

impl WindowInfo {
    pub fn parse(json: &str) -> Option<Self> {
        let cursor = json_value(json, "cursor").filter(|value| value.starts_with('{')).and_then(|value| {
            Some((json_number(value, "x")? as f32, json_number(value, "y")? as f32))
        });
        Some(Self {
            width: json_number(json, "width")? as f32,
            height: json_number(json, "height")? as f32,
            scale: json_number(json, "scale").unwrap_or(1.0) as f32,
            front: json_value(json, "front").is_some_and(|value| value.starts_with("true")),
            cursor,
        })
    }
}

/// Where `"key":`'s value starts in a flat JSON object the host wrote.
fn json_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let quoted = format!("\"{key}\":");
    let at = json.find(&quoted)? + quoted.len();
    Some(json[at..].trim_start())
}

fn json_number(json: &str, key: &str) -> Option<f64> {
    let value = json_value(json, key)?;
    let end = value.find(|c: char| !(c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))).unwrap_or(value.len());
    value[..end].parse().ok()
}

fn json_text(json: &str, key: &str) -> Option<String> {
    let value = json_value(json, key)?.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let unit = u32::from_str_radix(&hex, 16).ok()?;
                    if (0xd800..0xdc00).contains(&unit) {
                        // A surrogate pair: the low half follows as \uXXXX.
                        let (Some('\\'), Some('u')) = (chars.next(), chars.next()) else { return None };
                        let low: String = chars.by_ref().take(4).collect();
                        let low = u32::from_str_radix(&low, 16).ok()?;
                        out.push(char::from_u32(0x10000 + ((unit - 0xd800) << 10) + (low.checked_sub(0xdc00)?))?);
                    } else {
                        out.push(char::from_u32(unit)?);
                    }
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

type BoxedOverlayHandler = Box<dyn Fn(&OverlayEvent<'_>) + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Overlay {
    table: *const OverlayApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Overlay {}
unsafe impl Sync for Overlay {}

impl Host {
    pub fn overlay(self) -> Result<Overlay, Status> {
        let table = self.lookup::<OverlayApiV1>(OVERLAY_INTERFACE_NAME, OVERLAY_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<OverlayApiV1>()
                && (*table).version >= OVERLAY_INTERFACE_VERSION
                && (&raw const (*table).show).cast::<Option<OverlayShowFn>>().read().is_some()
                && (&raw const (*table).draw).cast::<Option<OverlayDrawFn>>().read().is_some()
                && (&raw const (*table).hide).cast::<Option<OverlayHideFn>>().read().is_some()
                && (&raw const (*table).add_image).cast::<Option<OverlayAddImageFn>>().read().is_some()
                && (&raw const (*table).remove_image).cast::<Option<OverlayRemoveImageFn>>().read().is_some()
                && (&raw const (*table).set_handler).cast::<Option<OverlaySetHandlerFn>>().read().is_some()
                && (&raw const (*table).window).cast::<Option<OverlayWindowFn>>().read().is_some()
        };
        valid.then_some(Overlay { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Overlay {
    /// Shows a surface, or places one already shown again.
    pub fn show(self, surface: &str, placement: &Placement) -> Result<(), Status> {
        self.show_json(surface, &placement.json())
    }

    /// [`Overlay::show`] with the placement as JSON.
    pub fn show_json(self, surface: &str, placement: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: both texts are lent for this call.
        status_result(unsafe {
            (table.show)(table.context, PcStr::from_borrowed(surface), PcStr::from_borrowed(placement))
        })
    }

    /// What a shown surface draws from now on.
    pub fn draw(self, surface: &str, drawing: &Drawing) -> Result<(), Status> {
        self.draw_json(surface, &drawing.json())
    }

    /// [`Overlay::draw`] with the drawing as JSON.
    pub fn draw_json(self, surface: &str, drawing: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: both texts are lent for this call.
        status_result(unsafe {
            (table.draw)(table.context, PcStr::from_borrowed(surface), PcStr::from_borrowed(drawing))
        })
    }

    /// Removes a surface.
    pub fn hide(self, surface: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: the name is lent for this call.
        status_result(unsafe { (table.hide)(table.context, PcStr::from_borrowed(surface)) })
    }

    /// Gives the host a PNG or JPEG image; returns its ID.
    pub fn add_image(self, encoded: &[u8]) -> Result<u32, Status> {
        self.add(encoded, 0, 0)
    }

    /// Gives the host `width * height` RGBA pixels; returns their ID.
    pub fn add_rgba(self, rgba: &[u8], width: u32, height: u32) -> Result<u32, Status> {
        if width == 0 || height == 0 {
            return Err(INVALID_ARGUMENT);
        }
        self.add(rgba, width, height)
    }

    fn add(self, bytes: &[u8], width: u32, height: u32) -> Result<u32, Status> {
        let table = unsafe { &*self.table };
        let mut id = 0u32;
        // SAFETY: the bytes are lent for this call; `id` is written once.
        status_result(unsafe { (table.add_image)(table.context, PcBytes::from_borrowed(bytes), width, height, &mut id) })?;
        Ok(id)
    }

    /// Takes an image back.
    pub fn remove_image(self, id: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.remove_image)(table.context, id) })
    }

    /// Sets the handler told of clicks, keys and the rest on the plugin's
    /// surfaces.
    pub fn set_handler(self, handler: impl Fn(&OverlayEvent<'_>) + Send + Sync + 'static) -> Result<(), Status> {
        // The handler lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedOverlayHandler = Box::into_raw(Box::new(Box::new(handler)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the handler's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_handler)(table.context, Some(overlay_trampoline), user.cast()) })
    }

    pub fn clear_handler(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_handler)(table.context, None, ptr::null_mut()) })
    }

    /// Phoenix's window as JSON; see [`WindowInfo`].
    pub fn window_json(self) -> Result<String, Status> {
        let table = unsafe { &*self.table };
        let mut text = String::new();
        let sink = text_sink(&mut text);
        status_result(unsafe { (table.window)(table.context, &raw const sink) })?;
        Ok(text)
    }

    /// Phoenix's window: its size, scaling, whether it is in front and
    /// where the mouse is over it.
    pub fn window(self) -> Result<WindowInfo, Status> {
        WindowInfo::parse(&self.window_json()?).ok_or(ERROR)
    }
}

unsafe extern "C" fn overlay_trampoline(user: *mut c_void, kind: u32, surface: PcStr, json: PcStr) {
    let _ = catch_boundary(|| {
        // SAFETY: `user` is the handler `Overlay::set_handler` registered;
        // the text is lent for this call.
        let handler = unsafe { &*user.cast::<BoxedOverlayHandler>() };
        let (Ok(surface), Ok(json)) = (unsafe { surface.as_str() }, unsafe { json.as_str() }) else { return };
        handler(&OverlayEvent { kind, surface, json });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_laid_out_as_the_header_says() {
        assert_eq!(size_of::<OverlayApiV1>(), 72);
        assert_eq!(std::mem::offset_of!(OverlayApiV1, show), 16);
        assert_eq!(std::mem::offset_of!(OverlayApiV1, window), 64);
    }

    #[test]
    fn placements_and_drawings_are_json() {
        let placement = Placement::window(Spot::BottomRight, 340.5, 90.0).offset(-16.0, -16.0).input(Input::Clicks);
        assert_eq!(
            placement.json(),
            r#"{"anchor":"window","at":"bottom-right","x":-16,"y":-16,"width":340.5,"height":90,"input":"clicks"}"#
        );
        let mut drawing = Drawing::new();
        drawing.rect(0.0, 0.0, 10.0, 10.0, 4.0, "#2b2d31").opacity(0.5);
        drawing.text(Text::new("a \"b\"", 1.0, 2.0, 3.0, 4.0).weight(600));
        drawing.image(3, 0.0, 0.0, 32.0, 32.0).radius(16.0).rotate(f32::NAN);
        assert_eq!(
            drawing.json(),
            concat!(
                r##"[{"rect":[0,0,10,10],"radius":4,"fill":"#2b2d31","opacity":0.5},"##,
                r##"{"text":"a \"b\"","box":[1,2,3,4],"color":"#dbdee1","size":14,"weight":600,"align":"start","valign":"start","wrap":false,"font":"text"},"##,
                r#"{"image":3,"box":[0,0,32,32],"radius":16,"rotate":0}]"#
            )
        );
    }

    #[test]
    fn events_and_the_window_are_read() {
        let event = OverlayEvent { kind: OVERLAY_EVENT_CLICK, surface: "s", json: r#"{"x":12.5,"y":-3,"button":"left"}"# };
        assert_eq!(event.point(), Some((12.5, -3.0)));
        assert_eq!(event.text("button").as_deref(), Some("left"));
        let key = OverlayEvent { kind: OVERLAY_EVENT_KEY, surface: "s", json: r#"{"key":"Enter","ctrl":false,"shift":true,"alt":false}"# };
        assert_eq!(key.key().as_deref(), Some("Enter"));
        assert!(key.held("shift") && !key.held("ctrl"));
        let text = OverlayEvent { kind: OVERLAY_EVENT_TEXT, surface: "s", json: r#"{"text":"\"é😀"}"# };
        assert_eq!(text.text("text").as_deref(), Some("\"é😀"));
        let window = WindowInfo::parse(r#"{"width":1280,"height":720,"scale":1.25,"front":true,"cursor":{"x":5,"y":6}}"#);
        assert_eq!(window, Some(WindowInfo { width: 1280.0, height: 720.0, scale: 1.25, front: true, cursor: Some((5.0, 6.0)) }));
        let away = WindowInfo::parse(r#"{"width":1280,"height":720,"scale":1,"front":false,"cursor":null}"#).unwrap();
        assert_eq!(away.cursor, None);
    }
}
