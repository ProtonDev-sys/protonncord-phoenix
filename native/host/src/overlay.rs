//! `protoncord.overlay`: surfaces plugins draw on over Phoenix's window.
//!
//! Phoenix (GPUI) has no place for a plugin's own interface, so each
//! surface is a layered window of the host's, owned by Phoenix's main
//! window: Windows keeps it above that window and hides, shows and closes
//! it with it, and it opens on the same desktop (under a test, the hidden
//! one). A thread of the host's own makes the windows, places them against
//! Phoenix's window or the mouse at every frame, and draws what the plugin
//! last handed it with Direct2D (`paint.rs`), at most `MAX_OVERLAY_FRAMES`
//! times a second. Text is drawn in Phoenix's own font, which the host
//! finds inside Phoenix (`faces.rs`).
//!
//! A surface that takes nothing lets clicks through to Phoenix. One that
//! takes clicks never takes the keyboard; only one that takes keys does, as
//! the plugin asked. Clicks, keys and the rest reach the plugin on a thread
//! of its own (`Lane`), in order, and never hold up Phoenix or the host.
//! Unloading a plugin removes its surfaces and images.
//!
//! The host's own dialogs (`dialog.rs`) are drawn the same way: its
//! questions (`ask.rs`) and the windows it shows for plugins
//! (`plugin_window.rs`). One shows at a time, and plugins' surfaces are gone
//! meanwhile.

use crate::log;
use protoncord_phoenix_api::{
    CONFLICT, INVALID_ARGUMENT, MAX_OVERLAY_COMMANDS, MAX_OVERLAY_FRAMES, MAX_OVERLAY_IMAGE_MEMORY,
    MAX_OVERLAY_IMAGE_PIXELS, MAX_OVERLAY_IMAGE_SIDE, MAX_OVERLAY_IMAGES, MAX_OVERLAY_NAME, MAX_OVERLAY_SIDE,
    MAX_OVERLAY_SURFACES, MAX_OVERLAY_TEXT, NOT_FOUND, OK, OVERLAY_EVENT_BLUR, OVERLAY_EVENT_CLICK, OVERLAY_EVENT_KEY,
    OVERLAY_EVENT_LEAVE, OVERLAY_EVENT_MOVE, OVERLAY_EVENT_TEXT, OVERLAY_EVENT_WHEEL, Status,
};
use serde_json::{Map, Value};
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, ClientToScreen,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ,
        ScreenToClient, SelectObject,
    },
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{
            GetFocus, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
        },
        WindowsAndMessaging::*,
    },
};

mod ask;
mod dialog;
mod faces;
mod measure;
mod note;
mod paint;
mod plugin_window;
mod text;

pub(crate) use ask::{Answer, Question, ask};
pub(crate) use measure::edges as text_edges;
pub(crate) use note::copied;
pub(crate) use plugin_window::{ask_for_text, show as show_text};
pub(crate) use text::{Mark, runs as marked_runs};

/// What a plugin's handler is given: the event's kind, the surface's name
/// (a shortcut's ID for `protoncord.shortcuts`) and its JSON.
pub(crate) type Handler = Arc<dyn Fn(u32, &str, &str) + Send + Sync>;

/// The most events waiting for one plugin; past that, new ones are dropped.
const MOST_WAITING: usize = 256;
/// Not in `WindowsAndMessaging`.
const WM_MOUSELEAVE: u32 = 0x02a3;
const WM_IME_STARTCOMPOSITION: u32 = 0x010d;
/// The left button, among the buttons a mouse message says are down.
const MK_LBUTTON: usize = 0x0001;

/// The first of the host's own owners of surfaces, above any plugin's: a
/// plugin's window has one of them, each more than the last, and the host's
/// question the last of all.
const WINDOWS: u64 = u64::MAX - (1 << 32);
/// The left button was let go. Only the host's own surfaces are told, which
/// also hear of the mouse outside them while it is down.
const EVENT_RELEASED: u32 = u32::MAX;

/// The mouse's pointer over a surface of the host's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Pointer {
    #[default]
    Arrow,
    Hand,
    /// Over text that can be typed in or selected.
    Text,
}

/// A plugin's events, told on a thread of its own, in order. Dropping it
/// ends the thread once what is waiting has been told.
pub(crate) struct Lane {
    sender: SyncSender<(u32, String, String)>,
    full: AtomicBool,
}

impl Lane {
    pub(crate) fn new(handler: Handler, name: &str) -> Option<Self> {
        let (sender, receiver) = sync_channel::<(u32, String, String)>(MOST_WAITING);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for (kind, name, json) in receiver {
                    handler(kind, &name, &json);
                }
            })
            .ok()?;
        Some(Self { sender, full: AtomicBool::new(false) })
    }

    pub(crate) fn tell(&self, kind: u32, name: &str, json: String) {
        match self.sender.try_send((kind, name.to_owned(), json)) {
            Ok(()) => self.full.store(false, Ordering::Relaxed),
            Err(TrySendError::Full(_)) => {
                if !self.full.swap(true, Ordering::Relaxed) {
                    log("overlay", "WARN", "a plugin is not keeping up with its events; some were dropped");
                }
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

/// Where a surface goes, as the plugin placed it. Lengths are Phoenix's
/// logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    cursor: bool,
    /// The point of the window (or the mouse) and of the surface that are
    /// put together, as fractions of each.
    at: (f32, f32),
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    input: Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    None,
    Clicks,
    Keyboard,
}

/// The largest coordinate or length a plugin may give.
const FARTHEST: f64 = 100_000.0;

fn spot(name: &str) -> Option<(f32, f32)> {
    Some(match name {
        "top-left" => (0.0, 0.0),
        "top" => (0.5, 0.0),
        "top-right" => (1.0, 0.0),
        "left" => (0.0, 0.5),
        "center" => (0.5, 0.5),
        "right" => (1.0, 0.5),
        "bottom-left" => (0.0, 1.0),
        "bottom" => (0.5, 1.0),
        "bottom-right" => (1.0, 1.0),
        _ => return None,
    })
}

/// A number a plugin gave for `key`, `default` when it gave none.
fn number(object: &Map<String, Value>, key: &str, default: f32) -> Result<f32, String> {
    match object.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_f64()
            .filter(|number| number.is_finite() && number.abs() <= FARTHEST)
            .map(|number| number as f32)
            .ok_or_else(|| format!("\"{key}\" is not a number the host takes")),
    }
}

fn only_keys(object: &Map<String, Value>, known: &[&str]) -> Result<(), String> {
    match object.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(format!("\"{key}\" is not something the host knows")),
        None => Ok(()),
    }
}

pub(crate) fn parse_placement(json: &str) -> Result<Placement, String> {
    let value: Value = serde_json::from_str(json).map_err(|_| "the placement is not JSON".to_owned())?;
    let object = value.as_object().ok_or("the placement is not an object")?;
    only_keys(object, &["anchor", "at", "x", "y", "width", "height", "input"])?;
    let text = |key: &str, default: &'static str| -> Result<String, String> {
        match object.get(key) {
            None => Ok(default.to_owned()),
            Some(Value::String(text)) => Ok(text.clone()),
            Some(_) => Err(format!("\"{key}\" is not text")),
        }
    };
    let cursor = match text("anchor", "window")?.as_str() {
        "window" => false,
        "cursor" => true,
        _ => return Err("\"anchor\" is neither \"window\" nor \"cursor\"".into()),
    };
    let at = spot(&text("at", "top-left")?).ok_or("\"at\" is not a point the host knows")?;
    let input = match text("input", "none")?.as_str() {
        "none" => Input::None,
        "clicks" => Input::Clicks,
        "keyboard" => Input::Keyboard,
        _ => return Err("\"input\" is not \"none\", \"clicks\" or \"keyboard\"".into()),
    };
    let (width, height) = (number(object, "width", 0.0)?, number(object, "height", 0.0)?);
    let side = MAX_OVERLAY_SIDE as f32;
    if !(0.0..=side).contains(&width) || !(0.0..=side).contains(&height) {
        return Err(format!("a surface is at most {MAX_OVERLAY_SIDE} pixels a side"));
    }
    Ok(Placement { cursor, at, x: number(object, "x", 0.0)?, y: number(object, "y", 0.0)?, width, height, input })
}

/// Where a surface goes in Phoenix's client area, in its pixels: `None`
/// when it is anchored to a mouse that is not over the window. The surface
/// is kept inside the window.
fn place(placement: &Placement, client: (i32, i32), scale: f32, pointer: Option<(i32, i32)>) -> Option<RECT> {
    let (client_width, client_height) = (client.0.max(1), client.1.max(1));
    let length = |logical: f32, whole: i32| -> i32 {
        if logical <= 0.0 { whole } else { ((logical * scale).round() as i32).clamp(1, whole) }
    };
    let (width, height) = (length(placement.width, client_width), length(placement.height, client_height));
    let (anchor_x, anchor_y) = if placement.cursor {
        pointer?
    } else {
        ((client_width as f32 * placement.at.0) as i32, (client_height as f32 * placement.at.1) as i32)
    };
    let x = anchor_x - (width as f32 * placement.at.0) as i32 + (placement.x * scale).round() as i32;
    let y = anchor_y - (height as f32 * placement.at.1) as i32 + (placement.y * scale).round() as i32;
    let x = x.clamp(0, client_width - width);
    let y = y.clamp(0, client_height - height);
    Some(RECT { left: x, top: y, right: x + width, bottom: y + height })
}

/// A colour as straight red, green, blue and alpha from 0 to 1.
pub(crate) type Colour = [f32; 4];

pub(crate) fn colour(text: &str) -> Option<Colour> {
    let hex = text.strip_prefix('#')?;
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |at: usize| u8::from_str_radix(&hex[at..at + 1], 16).ok();
    let pair = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    let [r, g, b, a] = match hex.len() {
        3 => [digit(0)? * 17, digit(1)? * 17, digit(2)? * 17, 255],
        6 => [pair(0)?, pair(2)?, pair(4)?, 255],
        8 => [pair(0)?, pair(2)?, pair(4)?, pair(6)?],
        _ => return None,
    };
    Some([r, g, b, a].map(|channel| f32::from(channel) / 255.0))
}

/// Which of Phoenix's fonts a text is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Font {
    Text,
    Code,
    Headings,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Shape {
    Rect { area: [f32; 4], radius: f32 },
    Ellipse { centre: [f32; 2], radii: [f32; 2] },
    Line { from: [f32; 2], to: [f32; 2] },
    Text { text: String, area: [f32; 4], size: f32, weight: u32, italic: bool, align: u8, valign: u8, wrap: bool, font: Font },
    Image { id: u32, area: [f32; 4], source: Option<[f32; 4]>, radius: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Command {
    pub(crate) shape: Shape,
    pub(crate) fill: Option<Colour>,
    pub(crate) stroke: Option<Colour>,
    pub(crate) width: f32,
    pub(crate) opacity: f32,
    /// Degrees clockwise about the centre of the command's box.
    pub(crate) rotate: f32,
}

impl Command {
    /// The box the command is turned about.
    pub(crate) fn centre(&self) -> (f32, f32) {
        match &self.shape {
            Shape::Rect { area, .. } | Shape::Text { area, .. } | Shape::Image { area, .. } => {
                (area[0] + area[2] / 2.0, area[1] + area[3] / 2.0)
            }
            Shape::Ellipse { centre, .. } => (centre[0], centre[1]),
            Shape::Line { from, to } => ((from[0] + to[0]) / 2.0, (from[1] + to[1]) / 2.0),
        }
    }
}

const COMMAND_KEYS: &[&str] = &[
    "rect", "ellipse", "line", "text", "image", "box", "fill", "stroke", "width", "radius", "color", "size", "weight",
    "align", "valign", "wrap", "font", "source", "opacity", "rotate",
];

/// `count` numbers under `key`; lengths (from `lengths` on) may not be
/// negative.
fn numbers<const N: usize>(object: &Map<String, Value>, key: &str, lengths: usize) -> Result<[f32; N], String> {
    let list = object.get(key).and_then(Value::as_array).filter(|list| list.len() == N);
    let list = list.ok_or_else(|| format!("\"{key}\" is not a list of {N} numbers"))?;
    let mut out = [0.0; N];
    for (at, value) in list.iter().enumerate() {
        let number = value
            .as_f64()
            .filter(|number| number.is_finite() && number.abs() <= FARTHEST && (at < lengths || *number >= 0.0))
            .ok_or_else(|| format!("\"{key}\" has a number the host does not take"))?;
        out[at] = number as f32;
    }
    Ok(out)
}

fn colour_of(object: &Map<String, Value>, key: &str) -> Result<Option<Colour>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value.as_str().and_then(colour).map(Some).ok_or_else(|| format!("\"{key}\" is not a colour")),
    }
}

fn alignment(object: &Map<String, Value>, key: &str) -> Result<u8, String> {
    match object.get(key).map(Value::as_str) {
        None | Some(Some("start")) => Ok(0),
        Some(Some("center")) => Ok(1),
        Some(Some("end")) => Ok(2),
        _ => Err(format!("\"{key}\" is not \"start\", \"center\" or \"end\"")),
    }
}

fn parse_command(value: &Value) -> Result<Command, String> {
    let object = value.as_object().ok_or("a command is not an object")?;
    only_keys(object, COMMAND_KEYS)?;
    let shapes = ["rect", "ellipse", "line", "text", "image"].iter().filter(|key| object.contains_key(**key)).count();
    if shapes != 1 {
        return Err("a command must be one of rect, ellipse, line, text or image".into());
    }
    let length = |key: &str, default: f32| -> Result<f32, String> {
        let value = number(object, key, default)?;
        if value < 0.0 { Err(format!("\"{key}\" is less than 0")) } else { Ok(value) }
    };
    let shape = if object.contains_key("rect") {
        Shape::Rect { area: numbers(object, "rect", 2)?, radius: length("radius", 0.0)? }
    } else if object.contains_key("ellipse") {
        let [x, y, rx, ry] = numbers(object, "ellipse", 2)?;
        Shape::Ellipse { centre: [x, y], radii: [rx, ry] }
    } else if object.contains_key("line") {
        let [x1, y1, x2, y2] = numbers(object, "line", 4)?;
        Shape::Line { from: [x1, y1], to: [x2, y2] }
    } else if let Some(text) = object.get("text") {
        let text = text.as_str().ok_or("\"text\" is not text")?;
        if text.len() > MAX_OVERLAY_TEXT {
            return Err(format!("a text is more than {MAX_OVERLAY_TEXT} bytes"));
        }
        let size = number(object, "size", 14.0)?;
        if !(1.0..=200.0).contains(&size) {
            return Err("\"size\" is not from 1 to 200".into());
        }
        let weight = number(object, "weight", 400.0)?;
        if !(100.0..=950.0).contains(&weight) {
            return Err("\"weight\" is not from 100 to 950".into());
        }
        let font = match object.get("font").map(Value::as_str) {
            None | Some(Some("text")) => Font::Text,
            Some(Some("code")) => Font::Code,
            Some(Some("headings")) => Font::Headings,
            _ => return Err("\"font\" is not \"text\", \"code\" or \"headings\"".into()),
        };
        let wrap = match object.get("wrap") {
            None => false,
            Some(Value::Bool(wrap)) => *wrap,
            Some(_) => return Err("\"wrap\" is not true or false".into()),
        };
        Shape::Text {
            text: text.to_owned(),
            area: numbers(object, "box", 2)?,
            size,
            weight: weight as u32,
            italic: false,
            align: alignment(object, "align")?,
            valign: alignment(object, "valign")?,
            wrap,
            font,
        }
    } else {
        let id = object
            .get("image")
            .and_then(Value::as_u64)
            .and_then(|id| u32::try_from(id).ok())
            .ok_or("\"image\" is not an image's ID")?;
        let source = if object.contains_key("source") { Some(numbers(object, "source", 2)?) } else { None };
        Shape::Image { id, area: numbers(object, "box", 2)?, source, radius: length("radius", 0.0)? }
    };
    let mut fill = colour_of(object, "fill")?;
    if let Shape::Text { .. } = shape {
        fill = Some(colour_of(object, "color")?.unwrap_or([0.86, 0.87, 0.88, 1.0]));
    } else if object.contains_key("color") {
        return Err("\"color\" is only for text".into());
    }
    let stroke = colour_of(object, "stroke")?;
    if matches!(shape, Shape::Line { .. }) && stroke.is_none() {
        return Err("a line needs a \"stroke\"".into());
    }
    let opacity = number(object, "opacity", 1.0)?.clamp(0.0, 1.0);
    Ok(Command { shape, fill, stroke, width: length("width", 1.0)?.min(1000.0), opacity, rotate: number(object, "rotate", 0.0)? })
}

pub(crate) fn parse_drawing(json: &str) -> Result<Vec<Command>, String> {
    let value: Value = serde_json::from_str(json).map_err(|_| "the drawing is not JSON".to_owned())?;
    let list = value.as_array().ok_or("the drawing is not a list")?;
    if list.len() > MAX_OVERLAY_COMMANDS {
        return Err(format!("a drawing has at most {MAX_OVERLAY_COMMANDS} commands"));
    }
    list.iter().map(parse_command).collect()
}

/// An image a plugin gave: premultiplied BGRA pixels, `0xAARRGGBB` each.
pub(crate) struct Picture {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u32>,
}

/// `width * height` RGBA pixels, not premultiplied, as a picture.
fn picture_from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<Picture> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_OVERLAY_IMAGE_SIDE
        || height > MAX_OVERLAY_IMAGE_SIDE
        || pixels > u64::from(MAX_OVERLAY_IMAGE_PIXELS)
        || rgba.len() as u64 != pixels * 4
    {
        return None;
    }
    let pixels = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, a]| {
            let times = |channel: u8| ((u32::from(channel) * u32::from(a) + 127) / 255) as u8;
            u32::from_le_bytes([times(b), times(g), times(r), a])
        })
        .collect();
    Some(Picture { width, height, pixels })
}

struct Surface {
    owner: u64,
    name: String,
    placement: Placement,
    drawing: Arc<Vec<Command>>,
    version: u64,
    pointer: Pointer,
    /// The foot of the caret, where text is typed: an input method composes
    /// there.
    caret: Option<(f32, f32)>,
}

impl Surface {
    fn new(owner: u64, name: &str, placement: Placement, version: u64) -> Self {
        let name = name.to_owned();
        Self { owner, name, placement, drawing: Arc::default(), version, pointer: Pointer::Arrow, caret: None }
    }
}

#[derive(Default)]
struct State {
    surfaces: Vec<Surface>,
    images: HashMap<(u64, u32), Arc<Picture>>,
    next_image: u32,
    /// Changes whenever an image is added or taken back.
    images_version: u64,
    next_version: u64,
    lanes: HashMap<u64, Lane>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// The overlay thread's ID, once it runs.
static THREAD: OnceLock<u32> = OnceLock::new();
/// A private message that wakes the overlay thread.
const WAKE: u32 = WM_APP + 0x50;

fn with_state<T>(work: impl FnOnce(&mut State) -> T) -> T {
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    work(state.get_or_insert_with(State::default))
}

pub(crate) fn available() -> Result<(), String> {
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_OVERLAY_NAME && name.bytes().all(|byte| byte.is_ascii_graphic() || byte == b' ')
}

pub(crate) fn show(owner: u64, name: &str, placement: &str) -> Status {
    if !valid_name(name) {
        return INVALID_ARGUMENT;
    }
    let placement = match parse_placement(placement) {
        Ok(placement) => placement,
        Err(why) => {
            log("overlay", "WARN", &format!("a plugin's surface was not shown: {why}"));
            return INVALID_ARGUMENT;
        }
    };
    let status = with_state(|state| {
        let version = state.next_version + 1;
        if let Some(surface) = state.surfaces.iter_mut().find(|surface| surface.owner == owner && surface.name == name) {
            surface.placement = placement;
            return OK;
        }
        if state.surfaces.iter().filter(|surface| surface.owner == owner).count() >= MAX_OVERLAY_SURFACES {
            return CONFLICT;
        }
        state.next_version = version;
        state.surfaces.push(Surface::new(owner, name, placement, version));
        log("overlay", "INFO", &format!("a plugin showed the surface \"{name}\""));
        OK
    });
    if status == OK {
        // The mouse is watched for surfaces placed against it.
        crate::shortcuts::watch();
        wake();
    }
    status
}

pub(crate) fn draw(owner: u64, name: &str, drawing: &str) -> Status {
    let drawing = match parse_drawing(drawing) {
        Ok(drawing) => drawing,
        Err(why) => {
            log("overlay", "WARN", &format!("a plugin's drawing was not taken: {why}"));
            return INVALID_ARGUMENT;
        }
    };
    let status = with_state(|state| {
        state.next_version += 1;
        let version = state.next_version;
        match state.surfaces.iter_mut().find(|surface| surface.owner == owner && surface.name == name) {
            Some(surface) => {
                surface.drawing = Arc::new(drawing);
                surface.version = version;
                OK
            }
            None => NOT_FOUND,
        }
    });
    if status == OK {
        wake();
    }
    status
}

/// Shows a surface of the host's own at `placement`, or moves it there.
fn put(owner: u64, name: &str, placement: Placement) {
    with_state(|state| match state.surfaces.iter_mut().find(|surface| surface.owner == owner && surface.name == name) {
        Some(surface) => surface.placement = placement,
        None => {
            state.next_version += 1;
            let version = state.next_version;
            state.surfaces.push(Surface::new(owner, name, placement, version));
        }
    });
    wake();
}

/// Draws a surface of the host's own.
fn put_drawing(owner: u64, name: &str, drawing: Vec<Command>) {
    with_state(|state| {
        state.next_version += 1;
        let version = state.next_version;
        if let Some(surface) = state.surfaces.iter_mut().find(|surface| surface.owner == owner && surface.name == name) {
            surface.drawing = Arc::new(drawing);
            surface.version = version;
        }
    });
    wake();
}

/// Sets the pointer and the caret's place on a surface of the host's own.
fn put_hints(owner: u64, name: &str, pointer: Pointer, caret: Option<(f32, f32)>) {
    with_state(|state| {
        if let Some(surface) = state.surfaces.iter_mut().find(|surface| surface.owner == owner && surface.name == name) {
            (surface.pointer, surface.caret) = (pointer, caret);
        }
    });
}

/// Gives a surface of the host's own a picture to draw.
fn put_picture(owner: u64, id: u32, picture: Picture) {
    with_state(|state| {
        state.images.insert((owner, id), Arc::new(picture));
        state.images_version += 1;
    });
}

/// Whose surfaces are shown alone, while the host shows a dialog: its
/// question's, else those of the plugin's window opened last.
fn front(state: &State) -> Option<u64> {
    state.surfaces.iter().map(|surface| surface.owner).filter(|&owner| owner >= WINDOWS).max()
}

/// Whether another of the host's dialogs is over the one of `owner`.
fn covered(owner: u64) -> bool {
    with_state(|state| front(state) > Some(owner))
}

/// Whether any dialog of the host's is there.
fn showing() -> bool {
    with_state(|state| front(state).is_some())
}

/// What a surface is called in the log: a plugin's window can have what the
/// user reads in its title.
fn called(owner: u64, name: &str) -> &str {
    if (WINDOWS..ask::HOST).contains(&owner) { "a plugin's window" } else { name }
}

pub(crate) fn hide(owner: u64, name: &str) -> Status {
    let found = with_state(|state| {
        let before = state.surfaces.len();
        state.surfaces.retain(|surface| !(surface.owner == owner && surface.name == name));
        before != state.surfaces.len()
    });
    if found {
        wake();
        OK
    } else {
        NOT_FOUND
    }
}

pub(crate) fn add_image(owner: u64, bytes: &[u8], width: u32, height: u32) -> Result<u32, Status> {
    let picture = if width == 0 && height == 0 {
        let (width, height, pixels) = crate::desktop::decode_with_alpha(bytes).ok_or_else(|| {
            log("overlay", "WARN", "a plugin's image is not a PNG or JPEG the host can read");
            INVALID_ARGUMENT
        })?;
        Picture { width, height, pixels }
    } else {
        picture_from_rgba(bytes, width, height).ok_or(INVALID_ARGUMENT)?
    };
    let memory = picture.pixels.len() * 4;
    let id = with_state(|state| {
        let own: Vec<&Arc<Picture>> =
            state.images.iter().filter(|((holder, _), _)| *holder == owner).map(|(_, picture)| picture).collect();
        let held: usize = own.iter().map(|picture| picture.pixels.len() * 4).sum();
        if own.len() >= MAX_OVERLAY_IMAGES || held + memory > MAX_OVERLAY_IMAGE_MEMORY {
            return Err(CONFLICT);
        }
        let mut id = state.next_image;
        loop {
            id = id.wrapping_add(1);
            if id != 0 && !state.images.contains_key(&(owner, id)) {
                break;
            }
        }
        state.next_image = id;
        state.images.insert((owner, id), Arc::new(picture));
        state.images_version += 1;
        Ok(id)
    })?;
    wake();
    Ok(id)
}

pub(crate) fn remove_image(owner: u64, id: u32) -> Status {
    let found = with_state(|state| {
        state.images_version += 1;
        state.images.remove(&(owner, id)).is_some()
    });
    if found {
        wake();
        OK
    } else {
        NOT_FOUND
    }
}

pub(crate) fn set_handler(owner: u64, handler: Option<Handler>) {
    let lane = handler.and_then(|handler| Lane::new(handler, "protoncord-overlay-events"));
    let old = with_state(|state| match lane {
        Some(lane) => state.lanes.insert(owner, lane),
        None => state.lanes.remove(&owner),
    });
    drop(old);
}

pub(crate) fn revoke(owner: u64) {
    let (lane, removed) = with_state(|state| {
        let before = state.surfaces.len() + state.images.len();
        state.surfaces.retain(|surface| surface.owner != owner);
        state.images.retain(|(holder, _), _| *holder != owner);
        let removed = before != state.surfaces.len() + state.images.len();
        if removed {
            state.images_version += 1;
        }
        (state.lanes.remove(&owner), removed)
    });
    drop(lane);
    if removed {
        if owner < WINDOWS {
            log("overlay", "INFO", "a plugin's surfaces were removed as it unloaded");
        }
        wake();
    }
}

fn tell(owner: u64, kind: u32, name: &str, json: String) {
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(lane) = state.as_ref().and_then(|state| state.lanes.get(&owner)) {
        lane.tell(kind, name, json);
    }
}

/// Phoenix's window's inside in screen pixels, and its scale.
fn client_area(phoenix: HWND) -> Option<(POINT, (i32, i32), f32)> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: plain queries of a live window; the outputs are locals.
    unsafe {
        if GetClientRect(phoenix, &mut rect) == 0 || ClientToScreen(phoenix, &mut origin) == 0 {
            return None;
        }
        let dpi = GetDpiForWindow(phoenix);
        Some((origin, (rect.right - rect.left, rect.bottom - rect.top), if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }))
    }
}

/// `{"width", "height", "scale", "front", "cursor"}` for Phoenix's window.
pub(crate) fn window_json() -> Option<String> {
    let phoenix = crate::window::handle();
    if phoenix.is_null() {
        return None;
    }
    let (_, (width, height), scale) = client_area(phoenix)?;
    // SAFETY: only asks which window is in front.
    let front = unsafe { GetForegroundWindow() };
    let front = front == phoenix || is_surface(front);
    crate::shortcuts::watch();
    let cursor = match crate::shortcuts::pointer() {
        Some((x, y)) => format!(r#"{{"x":{},"y":{}}}"#, logical(x, scale), logical(y, scale)),
        None => "null".to_owned(),
    };
    Some(format!(
        r#"{{"width":{},"height":{},"scale":{},"front":{front},"cursor":{cursor}}}"#,
        logical(width, scale),
        logical(height, scale),
        (scale * 100.0).round() / 100.0
    ))
}

fn logical(pixels: i32, scale: f32) -> f32 {
    ((pixels as f32 / scale) * 10.0).round() / 10.0
}

/// Asks the overlay thread to bring the windows in line with the surfaces,
/// starting it the first time.
fn wake() {
    let thread = *THREAD.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new().name("protoncord-overlay".into()).spawn(move || {
            let mut message = unsafe { std::mem::zeroed::<MSG>() };
            // SAFETY: makes this thread's message queue before it is named.
            unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE) };
            // SAFETY: plain call.
            let _ = sender.send(unsafe { GetCurrentThreadId() });
            run();
        });
        if started.is_err() {
            return 0;
        }
        receiver.recv_timeout(Duration::from_secs(5)).unwrap_or(0)
    });
    if thread != 0 {
        // SAFETY: posts to the overlay thread's own queue.
        unsafe { PostThreadMessageW(thread, WAKE, 0, 0) };
    }
}

/// A surface's window, as the overlay thread keeps it.
struct Live {
    window: HWND,
    owner: u64,
    name: String,
    input: Input,
    /// Phoenix's window it is owned by.
    phoenix: HWND,
    frame: Option<Frame>,
    rect: RECT,
    scale: f32,
    drawn: u64,
    images_drawn: u64,
    last_drawn: Option<Instant>,
    shown: bool,
    tracking: bool,
    last_move: Option<Instant>,
    pointer: Pointer,
    caret: Option<(f32, f32)>,
    /// The first half of a character typed that has two.
    high: Option<u16>,
}

/// A surface's pixels: a top-down 32-bit DIB in a memory DC.
struct Frame {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    width: i32,
    height: i32,
}

impl Frame {
    fn new(width: i32, height: i32) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..unsafe { std::mem::zeroed() }
            },
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: a DIB section and a memory DC, released by `Drop`.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap);
            Some(Self { dc, bitmap, previous, width, height })
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: the objects this frame made, released once.
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

thread_local! {
    static LIVES: RefCell<Vec<Live>> = const { RefCell::new(Vec::new()) };
}

/// The overlay windows' class.
const CLASS: &str = "ProtonnCordOverlay\0";
/// The frame timer's ID while it runs.
static TIMER: AtomicUsize = AtomicUsize::new(0);
/// How many surfaces are shown, for the log.
static SHOWN: AtomicU32 = AtomicU32::new(0);

fn is_surface(window: HWND) -> bool {
    if window.is_null() {
        return false;
    }
    let mut class = [0u16; 32];
    // SAFETY: the buffer is writable for its length.
    let length = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    let wanted: Vec<u16> = CLASS.trim_end_matches('\0').encode_utf16().collect();
    usize::try_from(length).is_ok_and(|length| class[..length] == wanted[..])
}

fn run() {
    let class: Vec<u16> = CLASS.encode_utf16().collect();
    // SAFETY: a window class whose procedure is `procedure`, registered once
    // on this thread.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let registered = RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(procedure),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        });
        if registered == 0 {
            log("overlay", "ERROR", "the overlay's window class could not be registered");
            return;
        }
    }
    let mut painter: Option<paint::Painter> = None;
    let mut message = unsafe { std::mem::zeroed::<MSG>() };
    loop {
        // SAFETY: this thread's own queue.
        let got = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if got == 0 || got == -1 {
            break;
        }
        if message.hwnd.is_null() && (message.message == WAKE || message.message == WM_TIMER) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reconcile(&mut painter)));
            continue;
        }
        // A key pressed with Ctrl types nothing. Windows knows only of a real
        // Ctrl, not of one a test holds.
        let types = !crate::test_input::modifier(crate::shortcuts::VK_CONTROL).unwrap_or(false);
        // SAFETY: a message of this thread's windows.
        unsafe {
            if types {
                TranslateMessage(&message);
            }
            DispatchMessageW(&message);
        }
    }
}

/// What a surface is to show, as the plugin last said.
struct Wanted {
    owner: u64,
    name: String,
    placement: Placement,
    drawing: Arc<Vec<Command>>,
    version: u64,
    pointer: Pointer,
    caret: Option<(f32, f32)>,
}

/// Makes the windows match the surfaces: new windows for new surfaces,
/// none for removed ones, each placed and drawn as it is now wanted.
fn reconcile(painter: &mut Option<paint::Painter>) {
    let (wanted, images, images_version) = with_state(|state| {
        // While the host shows a dialog, nothing else is shown that could
        // cover it or stand beside it.
        let front = front(state);
        let wanted: Vec<Wanted> = state
            .surfaces
            .iter()
            .filter(|surface| front.is_none_or(|front| surface.owner == front))
            .map(|surface| Wanted {
                owner: surface.owner,
                name: surface.name.clone(),
                placement: surface.placement,
                drawing: Arc::clone(&surface.drawing),
                version: surface.version,
                pointer: surface.pointer,
                caret: surface.caret,
            })
            .collect();
        (wanted, state.images.clone(), state.images_version)
    });
    let phoenix = crate::window::handle();
    LIVES.with_borrow_mut(|lives| {
        // Windows for surfaces no longer wanted, or wanted differently.
        lives.retain_mut(|live| {
            let keep = !phoenix.is_null()
                && live.phoenix == phoenix
                && wanted.iter().any(|wanted| {
                    wanted.owner == live.owner && wanted.name == live.name && wanted.placement.input == live.input
                });
            if !keep {
                close(live);
            }
            keep
        });
    });
    let ticking = !wanted.is_empty() && !phoenix.is_null();
    let timer = TIMER.load(Ordering::Relaxed);
    // SAFETY: the thread's own timer, set or ended.
    unsafe {
        if ticking && timer == 0 {
            TIMER.store(SetTimer(std::ptr::null_mut(), 0, 1000 / MAX_OVERLAY_FRAMES, None), Ordering::Relaxed);
        } else if !ticking && timer != 0 {
            KillTimer(std::ptr::null_mut(), timer);
            TIMER.store(0, Ordering::Relaxed);
        }
    }
    if !ticking {
        // With nothing to draw, neither Direct2D nor the fonts are kept.
        *painter = None;
        if SHOWN.swap(0, Ordering::Relaxed) != 0 {
            log("overlay", "INFO", "no surfaces are shown");
        }
        LIVES.with_borrow_mut(|lives| {
            for live in lives.drain(..) {
                close(&live);
            }
        });
        return;
    }
    let Some((origin, client, scale)) = client_area(phoenix) else { return };
    // SAFETY: plain queries of Phoenix's window.
    let showable = unsafe { IsWindowVisible(phoenix) != 0 && IsIconic(phoenix) == 0 };
    let pointer = crate::shortcuts::pointer();
    let frame_time = Duration::from_millis(u64::from(1000 / MAX_OVERLAY_FRAMES));
    for wanted in &wanted {
        let exists = LIVES.with_borrow(|lives| lives.iter().any(|live| live.owner == wanted.owner && live.name == wanted.name));
        if !exists {
            let Some(live) = create(phoenix, wanted) else { continue };
            LIVES.with_borrow_mut(|lives| lives.push(live));
        }
        LIVES.with_borrow_mut(|lives| {
            let Some(live) = lives.iter_mut().find(|live| live.owner == wanted.owner && live.name == wanted.name) else {
                return;
            };
            (live.pointer, live.caret) = (wanted.pointer, wanted.caret);
            let rect = if showable { place(&wanted.placement, client, scale, pointer) } else { None };
            let Some(rect) = rect else {
                if live.shown {
                    // SAFETY: a window of this thread.
                    unsafe { ShowWindow(live.window, SW_HIDE) };
                    live.shown = false;
                }
                return;
            };
            let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
            let at = POINT { x: origin.x + rect.left, y: origin.y + rect.top };
            let resized = live.frame.as_ref().is_none_or(|frame| frame.width != width || frame.height != height);
            let uses_images = wanted.drawing.iter().any(|command| matches!(command.shape, Shape::Image { .. }));
            let stale = resized
                || live.drawn != wanted.version
                || live.scale != scale
                || (uses_images && live.images_drawn != images_version);
            let due = live.last_drawn.is_none_or(|last| last.elapsed() >= frame_time);
            if stale && due {
                if resized {
                    live.frame = Frame::new(width, height);
                }
                let Some(frame) = live.frame.as_ref() else { return };
                if painter.is_none() {
                    match paint::Painter::new() {
                        Ok(made) => *painter = Some(made),
                        Err(why) => {
                            log("overlay", "ERROR", &format!("surfaces cannot be drawn: {why}"));
                            return;
                        }
                    }
                }
                let Some(drawer) = painter.as_mut() else { return };
                if let Err(why) = drawer.paint(frame.dc, width, height, scale, &wanted.drawing, wanted.owner, &images) {
                    log("overlay", "WARN", &format!("a surface could not be drawn: {why}"));
                    *painter = None;
                    return;
                }
                let size = SIZE { cx: width, cy: height };
                let source = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                // SAFETY: the frame's DC holds the surface's pixels; the
                // window is a layered window of this thread.
                let updated = unsafe {
                    UpdateLayeredWindow(
                        live.window,
                        std::ptr::null_mut(),
                        &at,
                        &size,
                        frame.dc,
                        &source,
                        0,
                        &blend,
                        ULW_ALPHA,
                    )
                };
                if updated == 0 {
                    log("overlay", "WARN", "Windows did not take a surface's pixels");
                }
                if live.drawn == 0 {
                    log("overlay", "INFO", &format!("drew the surface \"{}\" at {width}x{height}", called(live.owner, &live.name)));
                }
                live.drawn = wanted.version.max(1);
                live.images_drawn = images_version;
                live.scale = scale;
                live.last_drawn = Some(Instant::now());
                live.rect = RECT { left: at.x, top: at.y, right: at.x + width, bottom: at.y + height };
            } else if live.frame.is_some() && (live.rect.left != at.x || live.rect.top != at.y) {
                // SAFETY: moves a window of this thread without activating it.
                unsafe {
                    SetWindowPos(
                        live.window,
                        std::ptr::null_mut(),
                        at.x,
                        at.y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
                live.rect = RECT { left: at.x, top: at.y, right: at.x + width, bottom: at.y + height };
            }
            if !live.shown && live.last_drawn.is_some() {
                // SAFETY: shows a window of this thread; only one that takes
                // keys is given the keyboard.
                unsafe {
                    ShowWindow(live.window, SW_SHOWNOACTIVATE);
                    if live.input == Input::Keyboard {
                        SetForegroundWindow(live.window);
                        SetFocus(live.window);
                    }
                }
                live.shown = true;
                let shown = SHOWN.fetch_add(1, Ordering::Relaxed) + 1;
                log("overlay", "INFO", &format!("showed the surface \"{}\" ({shown} shown)", called(live.owner, &live.name)));
            }
        });
    }
    SHOWN.store(LIVES.with_borrow(|lives| lives.iter().filter(|live| live.shown).count()) as u32, Ordering::Relaxed);
}

/// Closes a surface's window. One that has the keyboard gives it back to
/// Phoenix's first, so that what is typed next goes where it did before:
/// Windows does not always do so itself, with an owner of another thread.
/// That waits for Phoenix's thread, however busy it is, so the window is out
/// of sight by then.
fn close(live: &Live) {
    const AWAY: i32 = -32_000;
    // SAFETY: a window of this thread, whose input queue its owner shares.
    unsafe {
        if live.input == Input::Keyboard && GetFocus() == live.window {
            let only_moved = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(live.window, std::ptr::null_mut(), AWAY, AWAY, 0, 0, only_moved);
            SetFocus(live.phoenix);
        }
        DestroyWindow(live.window);
    }
}

fn create(phoenix: HWND, wanted: &Wanted) -> Option<Live> {
    let input = wanted.placement.input;
    let mut style = WS_EX_LAYERED | WS_EX_TOOLWINDOW;
    match input {
        Input::None => style |= WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
        Input::Clicks => style |= WS_EX_NOACTIVATE,
        Input::Keyboard => {}
    }
    let class: Vec<u16> = CLASS.encode_utf16().collect();
    let title: Vec<u16> = format!("{}\0", wanted.name).encode_utf16().collect();
    // SAFETY: a popup owned by Phoenix's window, of the class this thread
    // registered; it is destroyed on this thread.
    let window = unsafe {
        CreateWindowExW(
            style,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            phoenix,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        )
    };
    if window.is_null() {
        log("overlay", "WARN", "a surface's window could not be made");
        return None;
    }
    Some(Live {
        window,
        owner: wanted.owner,
        name: wanted.name.clone(),
        input,
        phoenix,
        frame: None,
        rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
        scale: 1.0,
        drawn: 0,
        images_drawn: 0,
        last_drawn: None,
        shown: false,
        tracking: false,
        last_move: None,
        pointer: wanted.pointer,
        caret: wanted.caret,
        high: None,
    })
}

#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmGetContext(window: HWND) -> *mut core::ffi::c_void;
    fn ImmReleaseContext(window: HWND, context: *mut core::ffi::c_void) -> i32;
    fn ImmSetCompositionWindow(context: *mut core::ffi::c_void, form: *const CompositionForm) -> i32;
}

/// Windows' `COMPOSITIONFORM`.
#[repr(C)]
struct CompositionForm {
    style: u32,
    at: POINT,
    area: RECT,
}

/// Has an input method show what it composes where the caret is, not in the
/// surface's corner. Its finished text comes as characters typed.
fn compose_at_caret(live: &Live) {
    /// `CFS_POINT`.
    const POINT_GIVEN: u32 = 0x0002;
    let Some((x, y)) = live.caret else { return };
    let at = POINT { x: (x * live.scale) as i32, y: (y * live.scale) as i32 };
    let form = CompositionForm { style: POINT_GIVEN, at, area: RECT { left: 0, top: 0, right: 0, bottom: 0 } };
    // SAFETY: the window's own input context, on its thread, given back.
    unsafe {
        let context = ImmGetContext(live.window);
        if !context.is_null() {
            ImmSetCompositionWindow(context, &form);
            ImmReleaseContext(live.window, context);
        }
    }
}

/// A point in a surface's own pixels as the plugin's logical ones.
fn point_json(live: &Live, x: i32, y: i32) -> String {
    format!(r#""x":{},"y":{}"#, logical(x, live.scale), logical(y, live.scale))
}

fn modifier_json() -> String {
    format!(
        r#""ctrl":{},"shift":{},"alt":{}"#,
        crate::shortcuts::held(crate::shortcuts::VK_CONTROL),
        crate::shortcuts::held(crate::shortcuts::VK_SHIFT),
        crate::shortcuts::held(crate::shortcuts::VK_MENU)
    )
}

fn json_text(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(window, message, wparam, lparam)));
    match handled {
        Ok(Some(result)) => result,
        // SAFETY: Windows' own handling of the message.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// What a surface's window does with a message: `None` leaves it to
/// Windows.
fn handle(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    // A test has the host stand in for an input method.
    if crate::test_input::composes(message) {
        crate::test_input::compose(window, wparam, lparam);
        return Some(0);
    }
    let x = i32::from(lparam as u16 as i16);
    let y = i32::from((lparam >> 16) as u16 as i16);
    LIVES.with(|lives| {
        // A message Windows sends while the overlay thread is itself
        // changing the windows (showing, moving, destroying) is left to
        // Windows.
        let mut lives = lives.try_borrow_mut().ok()?;
        let live = lives.iter_mut().find(|live| live.window == window)?;
        let (owner, name) = (live.owner, live.name.clone());
        let own = owner >= WINDOWS;
        match message {
            WM_MOUSEACTIVATE => {
                let answer = if live.input == Input::Keyboard { MA_ACTIVATE } else { MA_NOACTIVATE };
                Some(answer as LRESULT)
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN if live.input != Input::None => {
                let button = match message {
                    WM_LBUTTONDOWN => "left",
                    WM_RBUTTONDOWN => "right",
                    _ => "middle",
                };
                let mut json = format!(r#"{{{},"button":"{button}""#, point_json(live, x, y));
                if own {
                    json.push_str(&format!(",{}", modifier_json()));
                    if message == WM_LBUTTONDOWN {
                        // SAFETY: a window of this thread.
                        unsafe { SetCapture(window) };
                    }
                }
                json.push('}');
                tell(owner, OVERLAY_EVENT_CLICK, &name, json);
                Some(0)
            }
            WM_LBUTTONUP if own => {
                // SAFETY: gives back what this thread's window took.
                unsafe { ReleaseCapture() };
                tell(owner, EVENT_RELEASED, &name, "{}".to_owned());
                Some(0)
            }
            WM_MOUSEMOVE if live.input != Input::None => {
                if !live.tracking {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: window,
                        dwHoverTime: 0,
                    };
                    // SAFETY: asks to be told when the mouse leaves this window.
                    live.tracking = unsafe { TrackMouseEvent(&mut track) } != 0;
                }
                // At most 30 a second.
                if live.last_move.is_none_or(|last| last.elapsed() >= Duration::from_millis(33)) {
                    live.last_move = Some(Instant::now());
                    let held = if own && wparam & MK_LBUTTON != 0 { r#","held":true"# } else { "" };
                    tell(owner, OVERLAY_EVENT_MOVE, &name, format!("{{{}{held}}}", point_json(live, x, y)));
                }
                Some(0)
            }
            WM_MOUSELEAVE => {
                live.tracking = false;
                tell(owner, OVERLAY_EVENT_LEAVE, &name, "{}".to_owned());
                Some(0)
            }
            WM_MOUSEWHEEL if live.input != Input::None => {
                let mut point = POINT { x, y };
                // SAFETY: converts the wheel's screen point to this window's.
                unsafe { ScreenToClient(window, &mut point) };
                let delta = i32::from((wparam >> 16) as u16 as i16);
                let json = format!(r#"{{{},"delta":{delta}}}"#, point_json(live, point.x, point.y));
                tell(owner, OVERLAY_EVENT_WHEEL, &name, json);
                Some(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if live.input == Input::Keyboard => {
                let key = crate::shortcuts::key_name(wparam as u16)?;
                let json = format!(r#"{{"key":{},{}}}"#, json_text(key), modifier_json());
                tell(owner, OVERLAY_EVENT_KEY, &name, json);
                // Alt and F10 would open the window menu.
                Some(0)
            }
            WM_CHAR if live.input == Input::Keyboard => {
                if let Some(character) = typed(&mut live.high, wparam as u16) {
                    let text = json_text(character.encode_utf8(&mut [0; 4]));
                    tell(owner, OVERLAY_EVENT_TEXT, &name, format!(r#"{{"text":{text}}}"#));
                }
                Some(0)
            }
            WM_IME_STARTCOMPOSITION if own => {
                compose_at_caret(live);
                None
            }
            WM_SETCURSOR if own && lparam as u32 & 0xffff == HTCLIENT => {
                let shape = match live.pointer {
                    Pointer::Arrow => IDC_ARROW,
                    Pointer::Hand => IDC_HAND,
                    Pointer::Text => IDC_IBEAM,
                };
                // SAFETY: one of Windows' own pointers, set for this thread.
                unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), shape)) };
                Some(1)
            }
            // Asked to close, as Alt+F4 does a window: as Escape, for the
            // host to end what it shows. Windows would only take the window.
            WM_CLOSE if own => {
                if live.input == Input::Keyboard {
                    tell(owner, OVERLAY_EVENT_KEY, &name, r#"{"key":"Escape"}"#.to_owned());
                }
                Some(0)
            }
            WM_ACTIVATE if live.input == Input::Keyboard && wparam & 0xffff == WA_INACTIVE as usize => {
                tell(owner, OVERLAY_EVENT_BLUR, &name, "{}".to_owned());
                None
            }
            _ => None,
        }
    })
}

/// The character a UTF-16 unit typed finishes, `high` holding the first half
/// of one that has two. Control characters come from keys told of as keys.
fn typed(high: &mut Option<u16>, unit: u16) -> Option<char> {
    match (high.take(), unit) {
        (_, 0xd800..=0xdbff) => {
            *high = Some(unit);
            None
        }
        (Some(first), 0xdc00..=0xdfff) => char::decode_utf16([first, unit]).next().and_then(Result::ok),
        (_, unit) => char::from_u32(u32::from(unit)),
    }
    .filter(|character| !character.is_ascii_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_of_two_halves_are_typed_whole() {
        let mut high = None;
        let mut text = String::new();
        for unit in "a\u{1f600}\u{8}\u{7f}\u{e9}".encode_utf16() {
            text.extend(typed(&mut high, unit));
        }
        assert_eq!(text, "a\u{1f600}\u{e9}");
        // Half of one by itself is nothing.
        assert_eq!((typed(&mut high, 0xdc00), typed(&mut high, 0xd83d), typed(&mut high, 0x62)), (None, None, Some('b')));
    }

    #[test]
    fn the_question_is_over_every_window_and_a_window_over_the_ones_before() {
        let mut state = State::default();
        let mut put = |owner: u64| {
            state.surfaces.push(Surface::new(owner, "surface", parse_placement("{}").unwrap(), 1));
            front(&state)
        };
        assert_eq!(put(7), None);
        assert_eq!(put(WINDOWS + 1), Some(WINDOWS + 1));
        assert_eq!(put(WINDOWS + 2), Some(WINDOWS + 2));
        assert_eq!(put(ask::HOST), Some(ask::HOST));
        assert_eq!(put(WINDOWS + 3), Some(ask::HOST));
        // The plugin's title of a window stays out of the log.
        assert_eq!(called(WINDOWS + 3, "Password - InvisibleChat (plugin)"), "a plugin's window");
        assert_eq!((called(7, "palette"), called(ask::HOST, "Let it?")), ("palette", "Let it?"));
    }

    #[test]
    fn placements_are_read_strictly() {
        let placement = parse_placement(
            r#"{"anchor":"window","at":"bottom-right","x":-16,"y":-16,"width":340,"height":90,"input":"clicks"}"#,
        )
        .unwrap();
        assert_eq!(placement.at, (1.0, 1.0));
        assert_eq!(placement.input, Input::Clicks);
        assert!(!placement.cursor);
        assert_eq!(parse_placement("{}").unwrap(), Placement {
            cursor: false,
            at: (0.0, 0.0),
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            input: Input::None
        });
        assert!(parse_placement(r#"{"at":"middle"}"#).is_err());
        assert!(parse_placement(r#"{"width":-1}"#).is_err());
        assert!(parse_placement(r#"{"width":5000}"#).is_err());
        assert!(parse_placement(r#"{"x":1e9}"#).is_err());
        assert!(parse_placement(r#"{"colour":"red"}"#).is_err());
        assert!(parse_placement("[]").is_err());
    }

    #[test]
    fn surfaces_are_placed_inside_the_window() {
        let corner = parse_placement(r#"{"at":"bottom-right","x":-10,"y":-10,"width":100,"height":50}"#).unwrap();
        // 1.5 scale: 150 by 75 pixels, 15 in from the corner.
        let rect = place(&corner, (1000, 800), 1.5, None).unwrap();
        assert_eq!((rect.left, rect.top, rect.right, rect.bottom), (835, 710, 985, 785));
        let whole = parse_placement("{}").unwrap();
        let rect = place(&whole, (1000, 800), 1.0, None).unwrap();
        assert_eq!((rect.left, rect.top, rect.right, rect.bottom), (0, 0, 1000, 800));
        // Past the edge, it is pushed back in.
        let far = parse_placement(r#"{"x":5000,"y":-5000,"width":100,"height":100}"#).unwrap();
        let rect = place(&far, (1000, 800), 1.0, None).unwrap();
        assert_eq!((rect.left, rect.top), (900, 0));
        let mouse = parse_placement(r#"{"anchor":"cursor","at":"center","width":20,"height":20}"#).unwrap();
        assert!(place(&mouse, (1000, 800), 1.0, None).is_none());
        let rect = place(&mouse, (1000, 800), 1.0, Some((500, 400))).unwrap();
        assert_eq!((rect.left, rect.top), (490, 390));
    }

    #[test]
    fn colours_are_read() {
        assert_eq!(colour("#fff"), Some([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(colour("#ff000080").map(|c| (c[0], (c[3] * 255.0).round())), Some((1.0, 128.0)));
        assert_eq!(colour("red"), None);
        assert_eq!(colour("#12345"), None);
        assert_eq!(colour("#gggggg"), None);
    }

    #[test]
    fn drawings_are_read_strictly() {
        let drawing = parse_drawing(concat!(
            r##"[{"rect":[0,0,10,10],"radius":4,"fill":"#2b2d31","opacity":2},"##,
            r##"{"text":"hi","box":[1,2,3,4],"weight":600,"align":"center","wrap":true,"font":"code"},"##,
            r##"{"image":3,"box":[0,0,32,32],"source":[0,0,16,16],"rotate":45},"##,
            r##"{"line":[0,0,5,5],"stroke":"#fff","width":2},"##,
            r##"{"ellipse":[5,5,2,3],"fill":"#000"}]"##
        ))
        .unwrap();
        assert_eq!(drawing.len(), 5);
        assert_eq!(drawing[0].opacity, 1.0);
        assert!(matches!(&drawing[1].shape, Shape::Text { weight: 600, align: 1, wrap: true, font: Font::Code, .. }));
        assert_eq!(drawing[1].fill, Some([0.86, 0.87, 0.88, 1.0]));
        assert_eq!(drawing[2].centre(), (16.0, 16.0));
        assert_eq!(drawing[2].rotate, 45.0);
        for bad in [
            r#"{"rect":[0,0,10]}"#,
            r#"{"rect":[0,0,-1,10]}"#,
            r#"{"rect":[0,0,1,1],"text":"two"}"#,
            r#"{"rect":[0,0,1,1],"blur":3}"#,
            r##"{"rect":[0,0,1,1],"color":"#fff"}"##,
            r#"{"line":[0,0,1,1]}"#,
            r#"{"text":"x","box":[0,0,1,1],"size":0}"#,
            r#"{"text":"x","box":[0,0,1,1],"font":"comic"}"#,
            r#"{"image":-1,"box":[0,0,1,1]}"#,
            r#"{"ellipse":[0,0,1,1],"fill":"blue"}"#,
            r##"{"fill":"#fff"}"##,
        ] {
            assert!(parse_drawing(&format!("[{bad}]")).is_err(), "{bad}");
        }
        let long = format!(r#"[{{"text":"{}","box":[0,0,1,1]}}]"#, "x".repeat(MAX_OVERLAY_TEXT + 1));
        assert!(parse_drawing(&long).is_err());
        let many = format!("[{}]", vec![r#"{"rect":[0,0,1,1]}"#; MAX_OVERLAY_COMMANDS + 1].join(","));
        assert!(parse_drawing(&many).is_err());
    }

    #[test]
    fn rgba_images_are_premultiplied_within_bounds() {
        let picture = picture_from_rgba(&[255, 0, 0, 128, 0, 0, 255, 255], 2, 1).unwrap();
        assert_eq!(picture.pixels, [0x8080_0000, 0xff00_00ff]);
        assert!(picture_from_rgba(&[0; 7], 2, 1).is_none());
        assert!(picture_from_rgba(&[], 0, 0).is_none());
        assert!(picture_from_rgba(&[0; 4], 1, MAX_OVERLAY_IMAGE_SIDE + 1).is_none());
    }

    #[test]
    fn a_plugin_has_at_most_its_share_of_surfaces_and_images() {
        let owner = 0xfeed_0001;
        for at in 0..MAX_OVERLAY_SURFACES {
            assert_eq!(show_only(owner, &format!("s{at}")), OK);
        }
        assert_eq!(show_only(owner, "one more"), CONFLICT);
        assert_eq!(show_only(owner, "s0"), OK);
        assert_eq!(show_only(owner + 1, "s0"), OK);
        assert_eq!(show_only(owner, ""), INVALID_ARGUMENT);
        let pixel = [0u8, 0, 0, 255];
        let mut ids = Vec::new();
        for _ in 0..MAX_OVERLAY_IMAGES {
            ids.push(add_image(owner, &pixel, 1, 1).unwrap());
        }
        assert_eq!(add_image(owner, &pixel, 1, 1), Err(CONFLICT));
        assert_eq!(remove_image(owner, ids[0]), OK);
        assert_eq!(remove_image(owner, ids[0]), NOT_FOUND);
        assert!(add_image(owner, &pixel, 1, 1).is_ok());
        revoke(owner);
        revoke(owner + 1);
        with_state(|state| {
            assert!(state.surfaces.iter().all(|surface| surface.owner != owner));
            assert!(state.images.keys().all(|(holder, _)| *holder != owner));
        });
    }

    /// `show` without waking the overlay thread.
    fn show_only(owner: u64, name: &str) -> Status {
        if !valid_name(name) {
            return INVALID_ARGUMENT;
        }
        let placement = parse_placement("{}").unwrap();
        with_state(|state| {
            if state.surfaces.iter().any(|surface| surface.owner == owner && surface.name == name) {
                return OK;
            }
            if state.surfaces.iter().filter(|surface| surface.owner == owner).count() >= MAX_OVERLAY_SURFACES {
                return CONFLICT;
            }
            state.surfaces.push(Surface::new(owner, name, placement, 1));
            OK
        })
    }
}
