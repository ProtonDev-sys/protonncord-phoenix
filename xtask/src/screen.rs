//! Drives a test Phoenix window without the desktop's mouse or keyboard.
//!
//! The window is kept behind every other window and disabled for real input,
//! so a stray click from the user cannot reach it. Clicks are posted to it as
//! window messages, and its pixels are read with `PrintWindow` and Windows
//! OCR.

use crate::files::Result;
use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleBitmap,
            CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
            ReleaseDC, SelectObject,
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
        UI::{
            Input::KeyboardAndMouse::EnableWindow,
            WindowsAndMessaging::{
                EnumWindows,
                GW_OWNER,
                GetWindow,
                GetWindowRect,
                GetWindowTextW,
                GetWindowThreadProcessId,
                HWND_BOTTOM,
                IsIconic,
                IsWindowVisible,
                PostMessageW,
                SWP_NOACTIVATE,
                SWP_NOMOVE,
                SWP_NOSIZE,
                SWP_NOZORDER,
                SMTO_ABORTIFHUNG,
                SW_SHOWNOACTIVATE,
                SendMessageTimeoutW,
                SetWindowPos,
                ShowWindow,
                WM_CHAR,
                WM_CLOSE,
                WM_KEYDOWN,
                WM_KEYUP,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_MBUTTONDOWN,
                WM_MBUTTONUP,
                WM_RBUTTONDOWN,
                WM_RBUTTONUP,
                WM_COMMAND,
                EnumChildWindows,
                FindWindowExW,
                GetDlgCtrlID,
                GetDlgItem,
                GetClassNameW,
                GetParent,
                WM_GETTEXT,
                WM_SETTEXT,
                WM_MOUSEMOVE,
                WM_MOUSEWHEEL,
                WM_NCHITTEST,
            },
        },
    },
    core::{BOOL, w},
};

/// PW_RENDERFULLCONTENT: captures composited content while occluded.
const RENDER_FULL_CONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

fn error(context: &str, error: windows::core::Error) -> String {
    format!("{context}: {error}")
}

/// A visible top-level window of process `pid`. A minimized one (Phoenix can
/// restore its last window state) is shown again without being activated.
pub fn find_window(pid: u32) -> Option<HWND> {
    find_window_of(pid, 200)
}

/// [`find_window`] for a window at least `smallest` wide and tall: a
/// dialog is smaller than Phoenix ever is.
pub fn find_window_of(pid: u32, smallest: i32) -> Option<HWND> {
    struct Search {
        pid: u32,
        smallest: i32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        // SAFETY: state points at the Search below for this call.
        let search = unsafe { &mut *(state.0 as *mut Search) };
        let mut owner = 0;
        // SAFETY: read-only queries of a window EnumWindows supplied.
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut owner));
            if owner == search.pid
                && IsWindowVisible(window).as_bool()
                && GetWindow(window, GW_OWNER).is_err()
            {
                if IsIconic(window).as_bool() {
                    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                }
                let mut rect = RECT::default();
                if GetWindowRect(window, &mut rect).is_ok()
                    && rect.right - rect.left >= search.smallest
                    && rect.bottom - rect.top >= search.smallest
                {
                    search.found = Some(window);
                    return BOOL(0);
                }
            }
        }
        BOOL(1)
    }
    let mut search = Search { pid, smallest, found: None };
    // SAFETY: the callback only uses `search` during this call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found
}

/// A visible top-level window of process `pid` whose title starts with
/// `title`, such as a dialog the host opened.
pub fn find_window_titled(pid: u32, title: &str) -> Option<HWND> {
    struct Search<'a> {
        pid: u32,
        title: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        // SAFETY: state points at the Search below for this call.
        let search = unsafe { &mut *(state.0 as *mut Search<'_>) };
        let mut owner = 0;
        let mut text = [0u16; 256];
        // SAFETY: read-only queries of a window EnumWindows supplied.
        let length = unsafe {
            GetWindowThreadProcessId(window, Some(&mut owner));
            if owner != search.pid || !IsWindowVisible(window).as_bool() {
                return BOOL(1);
            }
            GetWindowTextW(window, &mut text)
        };
        if String::from_utf16_lossy(&text[..length.max(0) as usize]).starts_with(search.title) {
            search.found = Some(window);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { pid, title, found: None };
    // SAFETY: the callback only uses `search` during this call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found
}

/// Asks a window to close, as its close button does.
pub fn close(window: HWND) {
    // SAFETY: a posted message to a live window.
    unsafe {
        let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn wait_for_window(pid: u32, timeout: Duration) -> Result<HWND> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(window) = find_window(pid) {
            return Ok(window);
        }
        if Instant::now() > deadline {
            return Err(format!("Phoenix {pid} did not show a window"));
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Puts the window behind every other window without activating it, and
/// disables it for real input. Posted messages still arrive.
pub fn send_to_back(window: HWND) {
    // SAFETY: plain window management calls on a live window.
    unsafe {
        let _ = SetWindowPos(
            window,
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        let _ = EnableWindow(window, false);
    }
}

/// Whether the window can take real input, which [`send_to_back`] ends.
/// Windows gives the keyboard back to a window whose dialog closed only
/// while it can.
pub fn enable(window: HWND, enabled: bool) {
    // SAFETY: a plain window management call on a live window.
    unsafe {
        let _ = EnableWindow(window, enabled);
    }
}

/// A window's pixels, as 32-bit BGRA rows from the top.
pub struct Capture {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

impl Capture {
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 3] {
        let at = ((y * self.width + x) * 4) as usize;
        let bgra = &self.pixels[at..at + 4];
        [bgra[2], bgra[1], bgra[0]]
    }

    /// Where the DM or channel list ends: 440 pixels in, however wide the
    /// window is, and sooner in a narrow one. The conversation is past it.
    pub fn list_end(&self) -> i32 {
        (self.width / 3).min(440)
    }

    /// Saves the capture as a BMP, for looking at a failed check.
    pub fn save(&self, path: &Path) {
        let size = self.pixels.len() as u32;
        let mut bmp = Vec::with_capacity(54 + self.pixels.len());
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&(54 + size).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&self.width.to_le_bytes());
        bmp.extend_from_slice(&(-self.height).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&32u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&size.to_le_bytes());
        bmp.extend_from_slice(&[0; 16]);
        bmp.extend_from_slice(&self.pixels);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, bmp);
    }
}

pub fn capture(window: HWND) -> Result<Capture> {
    let mut rect = RECT::default();
    // SAFETY: GDI objects are created, used and released within this call.
    unsafe {
        GetWindowRect(window, &mut rect).map_err(|e| error("cannot read the window", e))?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return Err("the window has no area".into());
        }
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let previous = SelectObject(memory, bitmap.into());
        let printed = PrintWindow(window, memory, RENDER_FULL_CONTENT).as_bool();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        SelectObject(memory, previous);
        let rows = GetDIBits(
            memory,
            bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        if !printed || rows != height {
            return Err("cannot capture the window".into());
        }
        let mut capture = Capture {
            width,
            height,
            pixels,
        };
        add_surfaces(window, rect, &mut capture);
        Ok(capture)
    }
}

/// A line of recognized text, with its box in capture coordinates.
#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Line {
    pub fn center(&self) -> (i32, i32) {
        ((self.x + self.right) / 2, (self.y + self.bottom) / 2)
    }
}

pub fn read_text(capture: &Capture) -> Result<Vec<Line>> {
    Ok(read_words(capture)?.into_iter().map(|(line, _)| line).collect())
}

/// What [`read_text`] reads, then again the parts of each line that stand
/// apart, such as a label and the dropdown beside it, which are read as
/// one line when they are level: what to look for a control by.
pub fn read_parts(capture: &Capture) -> Result<Vec<Line>> {
    let read = read_words(capture)?;
    let parts: Vec<Line> = read.iter().flat_map(|(_, words)| parts(words)).collect();
    Ok(read.into_iter().map(|(line, _)| line).chain(parts).collect())
}

/// `words` in runs that follow one another, if there is more than one.
fn parts(words: &[Line]) -> Vec<Line> {
    let mut parts: Vec<Line> = Vec::new();
    for word in words {
        match parts.last_mut() {
            // A space is about a quarter of the line's height.
            Some(part) if word.x - part.right < (word.bottom - word.y).max(part.bottom - part.y) => {
                part.text = format!("{} {}", part.text, word.text);
                part.right = word.right;
                part.y = part.y.min(word.y);
                part.bottom = part.bottom.max(word.bottom);
            }
            _ => parts.push(word.clone()),
        }
    }
    if parts.len() > 1 { parts } else { Vec::new() }
}

/// What [`read_text`] reads, each line with its words and where each is:
/// buttons side by side are read as one line, and a word says where one of
/// them is.
pub fn read_words(capture: &Capture) -> Result<Vec<(Line, Vec<Line>)>> {
    // SAFETY: initializes WinRT for this thread; repeated calls are harmless.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let ocr = |e| error("OCR failed", e);
    let writer = DataWriter::new().map_err(ocr)?;
    writer.WriteBytes(&capture.pixels).map_err(ocr)?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &writer.DetachBuffer().map_err(ocr)?,
        BitmapPixelFormat::Bgra8,
        capture.width,
        capture.height,
        BitmapAlphaMode::Ignore,
    )
    .map_err(ocr)?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(ocr)?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(ocr)?
        .join()
        .map_err(ocr)?;
    // OCR straightens a picture it takes for tilted, by a degree or two on
    // some of these captures, and places the words in the straightened one.
    // Turning them back about the centre gives where they are in the capture:
    // near the edges the two differ by a row of the sidebar.
    let angle = result
        .TextAngle()
        .and_then(|angle| angle.Value())
        .unwrap_or(0.0)
        .to_radians();
    let (sin, cos) = angle.sin_cos();
    let centre = (f64::from(capture.width) / 2.0, f64::from(capture.height) / 2.0);
    let place = |x: f32, y: f32| {
        let (dx, dy) = (f64::from(x) - centre.0, f64::from(y) - centre.1);
        (
            (centre.0 + dx * cos - dy * sin).round() as i32,
            (centre.1 + dx * sin + dy * cos).round() as i32,
        )
    };
    let mut lines = Vec::new();
    for line in result.Lines().map_err(ocr)? {
        let words: Vec<_> = line.Words().map_err(ocr)?.into_iter().collect();
        let (Some(first), Some(last)) = (words.first(), words.last()) else {
            continue;
        };
        let (first, last) = (
            first.BoundingRect().map_err(ocr)?,
            last.BoundingRect().map_err(ocr)?,
        );
        // The last word places the line: a row's icon is sometimes read
        // as a first word, with a box that reaches into the next row. Each
        // is turned back from its own corner: across a line, a picture
        // taken for tilted by some degrees puts them rows apart.
        let (x, _) = place(first.X, first.Y);
        let (_, y) = place(last.X, last.Y);
        let (right, bottom) = place(last.X + last.Width, last.Y + last.Height);
        let mut placed = Vec::with_capacity(words.len());
        for word in &words {
            let rect = word.BoundingRect().map_err(ocr)?;
            let (x, y) = place(rect.X, rect.Y);
            let (right, bottom) = place(rect.X + rect.Width, rect.Y + rect.Height);
            placed.push(Line { text: word.Text().map_err(ocr)?.to_string(), x, y, right, bottom });
        }
        lines.push((
            Line {
                text: line.Text().map_err(ocr)?.to_string(),
                x,
                y,
                right,
                bottom,
            },
            placed,
        ));
    }
    Ok(lines)
}

/// Reads the part of `capture` from `left`, `top` to `right`, `bottom`,
/// drawn `zoom` times larger first, with the lines placed back in the
/// capture's pixels. OCR of the whole window drops small text and text
/// over a busy picture, such as a role list in a profile drawn over a
/// conversation, that it reads once the part is cut out and enlarged. As
/// [`read_parts`] does, it gives what stands apart in a line on its own too.
pub fn read_text_in(capture: &Capture, (left, top, right, bottom): (i32, i32, i32, i32), zoom: i32) -> Result<Vec<Line>> {
    let zoomed = zoomed(capture, (left, top, right, bottom), zoom).ok_or("the part to read is outside the capture")?;
    let (left, top) = (left.clamp(0, capture.width), top.clamp(0, capture.height));
    Ok(read_parts(&zoomed)?
        .into_iter()
        .map(|line| Line {
            x: left + line.x / zoom,
            y: top + line.y / zoom,
            right: left + line.right / zoom,
            bottom: top + line.bottom / zoom,
            text: line.text,
        })
        .collect())
}

/// A part of `capture` enlarged `zoom` times, its pixels blended between
/// their neighbours as an image viewer would.
fn zoomed(capture: &Capture, (left, top, right, bottom): (i32, i32, i32, i32), zoom: i32) -> Option<Capture> {
    let (left, top) = (left.clamp(0, capture.width), top.clamp(0, capture.height));
    let (right, bottom) = (right.clamp(left, capture.width), bottom.clamp(top, capture.height));
    let (width, height) = (right - left, bottom - top);
    if width == 0 || height == 0 || zoom < 1 {
        return None;
    }
    let (out_width, out_height) = (width * zoom, height * zoom);
    let mut pixels = vec![0u8; (out_width * out_height * 4) as usize];
    let source = |x: i32, y: i32, channel: usize| f32::from(capture.pixels[(((top + y) * capture.width + left + x) * 4) as usize + channel]);
    for oy in 0..out_height {
        let sy = ((oy as f32 + 0.5) / zoom as f32 - 0.5).clamp(0.0, (height - 1) as f32);
        let (y0, fy) = (sy.floor() as i32, sy.fract());
        let y1 = (y0 + 1).min(height - 1);
        for ox in 0..out_width {
            let sx = ((ox as f32 + 0.5) / zoom as f32 - 0.5).clamp(0.0, (width - 1) as f32);
            let (x0, fx) = (sx.floor() as i32, sx.fract());
            let x1 = (x0 + 1).min(width - 1);
            let at = ((oy * out_width + ox) * 4) as usize;
            for channel in 0..3 {
                let upper = source(x0, y0, channel) * (1.0 - fx) + source(x1, y0, channel) * fx;
                let lower = source(x0, y1, channel) * (1.0 - fx) + source(x1, y1, channel) * fx;
                pixels[at + channel] = (upper * (1.0 - fy) + lower * fy).round() as u8;
            }
            pixels[at + 3] = 255;
        }
    }
    Some(Capture {
        width: out_width,
        height: out_height,
        pixels,
    })
}

/// Posts a middle click at a point of a capture, as [`click`] does a left
/// one.
pub fn middle_click(window: HWND, x: i32, y: i32) {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and posted messages to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
        let position = LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff));
        let _ = PostMessageW(Some(window), WM_MOUSEMOVE, WPARAM(0), position);
        std::thread::sleep(std::time::Duration::from_millis(400));
        let _ = PostMessageW(Some(window), WM_MBUTTONDOWN, WPARAM(0x10), position);
        let _ = PostMessageW(Some(window), WM_MBUTTONUP, WPARAM(0), position);
    }
}

pub fn mouse_history(window: HWND, forward: bool) {
    let button = WPARAM(if forward { 2 << 16 } else { 1 << 16 });
    // SAFETY: post the XBUTTON pair only to the test window.
    unsafe {
        let _ = PostMessageW(Some(window), 0x020b, button, LPARAM(0));
        let _ = PostMessageW(Some(window), 0x020c, button, LPARAM(0));
    }
}

/// Posts a left click at a point of a capture; the real cursor never moves.
/// The move comes first, as a mouse's would: Phoenix takes a click only
/// while it believes the mouse is over its window. The host's test input
/// keeps it believing so, and keeps the real cursor out of it.
/// Every frame after the pause is the click's own, so a missing redraw
/// still shows.
pub fn click(window: HWND, x: i32, y: i32) {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and posted messages to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
        let position = LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff));
        let _ = PostMessageW(Some(window), WM_MOUSEMOVE, WPARAM(0), position);
        std::thread::sleep(std::time::Duration::from_millis(400));
        let _ = PostMessageW(Some(window), WM_LBUTTONDOWN, WPARAM(1), position);
        let _ = PostMessageW(Some(window), WM_LBUTTONUP, WPARAM(0), position);
    }
}

/// Posts two left clicks at a point of a capture, one soon after the
/// other, as a double click is; the real cursor never moves.
pub fn double_click(window: HWND, x: i32, y: i32) {
    click_times(window, x, y, 2);
}

/// As [`double_click`], with a third click: a triple click.
pub fn triple_click(window: HWND, x: i32, y: i32) {
    click_times(window, x, y, 3);
}

fn click_times(window: HWND, x: i32, y: i32, times: usize) {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and posted messages to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
        let position = LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff));
        let _ = PostMessageW(Some(window), WM_MOUSEMOVE, WPARAM(0), position);
        std::thread::sleep(std::time::Duration::from_millis(400));
        for _ in 0..times {
            let _ = PostMessageW(Some(window), WM_LBUTTONDOWN, WPARAM(1), position);
            let _ = PostMessageW(Some(window), WM_LBUTTONUP, WPARAM(0), position);
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    }
}

/// Posts a left-button drag from one point of a capture to another, in a
/// few steps, as a mouse selecting text would; the real cursor never moves.
pub fn press_and_move(window: HWND, from: (i32, i32), to: (i32, i32)) {
    press_and_hold(window, from, to);
    std::thread::sleep(std::time::Duration::from_millis(100));
    release(window, to);
}

/// Lets go of the left button at a point of a capture, after
/// [`press_and_hold`].
pub fn release(window: HWND, (x, y): (i32, i32)) {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and a posted message to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
        let _ = PostMessageW(Some(window), WM_LBUTTONUP, WPARAM(0), LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff)));
    }
}

/// Posts a left-button press at one point of a capture and moves to
/// another in a few steps, with the button still held: [`release`] lets it
/// go. The real cursor never moves.
pub fn press_and_hold(window: HWND, from: (i32, i32), to: (i32, i32)) {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and posted messages to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let at = |x: i32, y: i32| {
            let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
            LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff))
        };
        let _ = PostMessageW(Some(window), WM_MOUSEMOVE, WPARAM(0), at(from.0, from.1));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = PostMessageW(Some(window), WM_LBUTTONDOWN, WPARAM(1), at(from.0, from.1));
        for step in 1..=8 {
            let x = from.0 + (to.0 - from.0) * step / 8;
            let y = from.1 + (to.1 - from.1) * step / 8;
            std::thread::sleep(std::time::Duration::from_millis(40));
            let _ = PostMessageW(Some(window), WM_MOUSEMOVE, WPARAM(1), at(x, y));
        }
    }
}

/// Posts a right click at a point of a capture, as [`click`] posts a left
/// one: it opens the menu of what is there.
pub fn right_click(window: HWND, x: i32, y: i32) {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and posted messages to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
        let position = LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff));
        let _ = PostMessageW(Some(window), WM_MOUSEMOVE, WPARAM(0), position);
        std::thread::sleep(std::time::Duration::from_millis(400));
        let _ = PostMessageW(Some(window), WM_RBUTTONDOWN, WPARAM(2), position);
        let _ = PostMessageW(Some(window), WM_RBUTTONUP, WPARAM(0), position);
    }
}

fn title_of(window: HWND) -> String {
    let mut buffer = [0u16; 256];
    // SAFETY: a read-only query into a buffer of this size.
    let length = unsafe { GetWindowTextW(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

/// A visible top-level window of process `pid` whose title holds `title`,
/// owned or not: a dialog a plugin opened.
pub fn find_titled(pid: u32, title: &str) -> Option<HWND> {
    struct Search<'a> {
        pid: u32,
        title: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        // SAFETY: state points at the Search below for this call.
        let search = unsafe { &mut *(state.0 as *mut Search<'_>) };
        let mut owner = 0;
        // SAFETY: read-only queries of a window EnumWindows supplied.
        let visible = unsafe {
            GetWindowThreadProcessId(window, Some(&mut owner));
            IsWindowVisible(window).as_bool()
        };
        if owner == search.pid && visible && title_of(window).contains(search.title) {
            search.found = Some(window);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { pid, title, found: None };
    // SAFETY: the callback only uses `search` during this call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found
}

/// Presses the button labelled `label` in a dialog, as its click would:
/// the dialog is told the button was clicked. False if it has no such
/// button.
pub fn press_button(dialog: HWND, label: &str) -> bool {
    struct Search<'a> {
        label: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(child: HWND, state: LPARAM) -> BOOL {
        // SAFETY: state points at the Search below for this call.
        let search = unsafe { &mut *(state.0 as *mut Search<'_>) };
        if title_of(child).replace('&', "") == search.label {
            search.found = Some(child);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { label, found: None };
    // SAFETY: the callback only uses `search` during this call.
    let _ = unsafe { EnumChildWindows(Some(dialog), Some(visit), LPARAM(&raw mut search as isize)) };
    let Some(button) = search.found else { return false };
    // SAFETY: a read-only query and a posted message to live windows;
    // BN_CLICKED is 0, so the command's high word is clear.
    unsafe {
        let id = GetDlgCtrlID(button) as usize & 0xffff;
        let _ = PostMessageW(Some(dialog), WM_COMMAND, WPARAM(id), LPARAM(button.0 as isize));
    }
    true
}

/// Posts `text` as WM_CHAR messages to the text box of a dialog a plugin
/// asked with; the real keyboard is never used. False if it has none.
pub fn type_in_dialog(dialog: HWND, text: &str) -> bool {
    // SAFETY: a read-only query for a child of a live window.
    let Ok(entry) = (unsafe { FindWindowExW(Some(dialog), None, w!("Edit"), None) }) else { return false };
    type_text(entry, text);
    true
}

/// The text of a plugin dialog's body or text box: the host's control 100,
/// a rich edit or an edit. `None` if it has none.
pub fn dialog_text(dialog: HWND) -> Option<String> {
    // SAFETY: a read-only query for a child of a live window.
    let body = unsafe { GetDlgItem(Some(dialog), 100) }.ok()?;
    Some(text_of(body))
}

/// The file name box of a Save As or Open dialog.
pub fn file_name_box(dialog: HWND) -> Option<HWND> {
    fn class_of(window: HWND) -> String {
        let mut buffer = [0u16; 64];
        // SAFETY: a read-only query into a buffer of this size.
        let length = unsafe { GetClassNameW(window, &mut buffer) };
        String::from_utf16_lossy(&buffer[..length.max(0) as usize])
    }
    // In Save As the box is the edit (1001) of a plain combo box; the
    // address bar's edit has the same ID, in a ComboBoxEx32. In Open it is
    // the edit of the combo box in the ComboBoxEx32 with ID 1148.
    unsafe extern "system" fn visit(child: HWND, state: LPARAM) -> BOOL {
        // SAFETY: state points at the Option below for this call; the
        // queries are read-only.
        let found = unsafe { &mut *(state.0 as *mut Option<HWND>) };
        let parent = unsafe { GetParent(child) }.ok();
        let grandparent = parent.and_then(|parent| unsafe { GetParent(parent) }.ok());
        let save_as = unsafe { GetDlgCtrlID(child) } == 1001 && parent.is_some_and(|parent| class_of(parent) == "ComboBox");
        let open = grandparent.is_some_and(|grandparent| unsafe { GetDlgCtrlID(grandparent) } == 1148 && class_of(grandparent) == "ComboBoxEx32");
        if class_of(child) == "Edit" && (save_as || open) {
            *found = Some(child);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut found: Option<HWND> = None;
    // SAFETY: the callback only uses `found` during this call.
    let _ = unsafe { EnumChildWindows(Some(dialog), Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

/// The text in a control of another process, such as an edit box.
pub fn text_of(control: HWND) -> String {
    let mut buffer = [0u16; 1024];
    let mut length = 0usize;
    // SAFETY: WM_GETTEXT is marshalled to the control's process and writes
    // at most the buffer's length, which outlives the call.
    unsafe {
        let _ = SendMessageTimeoutW(
            control,
            WM_GETTEXT,
            WPARAM(buffer.len()),
            LPARAM(buffer.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut length),
        );
    }
    String::from_utf16_lossy(&buffer[..length.min(buffer.len())])
}

/// Empties a control of another process, such as an edit box.
pub fn clear_text(control: HWND) {
    let empty = [0u16];
    let mut answer = 0usize;
    // SAFETY: WM_SETTEXT is marshalled to the control's process; the text
    // outlives the call.
    unsafe {
        let _ = SendMessageTimeoutW(control, WM_SETTEXT, WPARAM(0), LPARAM(empty.as_ptr() as isize), SMTO_ABORTIFHUNG, 2000, Some(&mut answer));
    }
}

/// Posts a mouse move to a point of a capture, so the window renders a
/// frame; the real cursor never moves.
pub fn hover(window: HWND, x: i32, y: i32) {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: read-only queries and a posted message to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let _ = ClientToScreen(window, &mut origin);
        let (cx, cy) = (x - (origin.x - rect.left), y - (origin.y - rect.top));
        let position = LPARAM(((cy as isize) << 16) | (cx as isize & 0xffff));
        let _ = PostMessageW(Some(window), WM_MOUSEMOVE, WPARAM(0), position);
    }
}

/// Posts mouse-wheel `notches` (negative scrolls down) at a point of a
/// capture. WM_MOUSEWHEEL carries screen coordinates; the real cursor never
/// moves.
pub fn scroll(window: HWND, x: i32, y: i32, notches: i32) {
    let mut rect = RECT::default();
    // SAFETY: a read-only query and a posted message to a live window.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let (sx, sy) = (rect.left + x, rect.top + y);
        let position = LPARAM(((sy as isize) << 16) | (sx as isize & 0xffff));
        let delta = (notches * 120) as i16 as u16 as usize;
        let _ = PostMessageW(Some(window), WM_MOUSEWHEEL, WPARAM(delta << 16), position);
    }
}

/// What the window says is at a point of a capture, as a mouse there would
/// be told: `HTCLIENT`, `HTCAPTION`, `HTCLOSE` and so on. The move comes
/// first, as it does in [`click`]. `None` when the window does not answer.
pub fn hit_test(window: HWND, x: i32, y: i32) -> Option<isize> {
    hover(window, x, y);
    thread::sleep(Duration::from_millis(300));
    let mut rect = RECT::default();
    let mut answer = 0usize;
    // SAFETY: a read-only query and a message sent to a live window, given
    // up on if the window is hung.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
        let (sx, sy) = (rect.left + x, rect.top + y);
        let position = LPARAM(((sy as isize) << 16) | (sx as isize & 0xffff));
        let sent = SendMessageTimeoutW(
            window,
            WM_NCHITTEST,
            WPARAM(0),
            position,
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut answer),
        );
        (sent.0 != 0).then_some(answer as isize)
    }
}

/// Makes the window `width` by `height` where it stands, without activating
/// it, and returns the size it took: a window has a least size.
pub fn resize(window: HWND, width: i32, height: i32) -> (i32, i32) {
    let mut rect = RECT::default();
    // SAFETY: plain window management calls on a live window.
    unsafe {
        let _ = SetWindowPos(window, None, 0, 0, width, height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = GetWindowRect(window, &mut rect);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// Posts `text` as WM_CHAR messages to the focused control of a window; the
/// real keyboard is never used.
pub fn type_text(window: HWND, text: &str) {
    for unit in text.encode_utf16() {
        // SAFETY: posted messages to a live window.
        unsafe {
            let _ = PostMessageW(Some(window), WM_CHAR, WPARAM(unit as usize), LPARAM(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

/// Posts `text`, of lower-case letters and digits, as the presses of its
/// keys. Unlike [`type_text`], which posts the characters themselves, the
/// window's own message loop makes the characters of these, as it does of
/// the keys of a keyboard. The real keyboard is never used.
pub fn type_keys(window: HWND, text: &str) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW};
    for character in text.chars().filter(|character| character.is_ascii_lowercase() || character.is_ascii_digit()) {
        // A letter's key is named by its capital, a digit's by the digit.
        let vk = u32::from(character.to_ascii_uppercase());
        // SAFETY: a lookup in the keyboard layout.
        let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) };
        press_key(window, vk as usize, scan as isize);
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

/// Posts `count` Backspace presses, to clear a leftover draft.
pub fn press_backspace(window: HWND, count: usize) {
    const VK_BACK: usize = 0x08;
    let down = LPARAM(1 | (0x0E << 16));
    let up = LPARAM(1 | (0x0E << 16) | (1 << 30) | (1 << 31));
    for _ in 0..count {
        // SAFETY: posted messages to a live window.
        unsafe {
            let _ = PostMessageW(Some(window), WM_KEYDOWN, WPARAM(VK_BACK), down);
            let _ = PostMessageW(Some(window), WM_KEYUP, WPARAM(VK_BACK), up);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Posts an Enter key press and release.
pub fn press_enter(window: HWND) {
    const VK_RETURN: usize = 0x0D;
    let down = LPARAM(1 | (0x1C << 16));
    let up = LPARAM(1 | (0x1C << 16) | (1 << 30) | (1 << 31));
    // SAFETY: posted messages to a live window.
    unsafe {
        let _ = PostMessageW(Some(window), WM_KEYDOWN, WPARAM(VK_RETURN), down);
        let _ = PostMessageW(Some(window), WM_KEYUP, WPARAM(VK_RETURN), up);
    }
}

/// Posts an Escape press and release: it closes a message's editor
/// without saving.
pub fn press_escape(window: HWND) {
    const VK_ESCAPE: usize = 0x1B;
    let down = LPARAM(1 | (0x01 << 16));
    let up = LPARAM(1 | (0x01 << 16) | (1 << 30) | (1 << 31));
    // SAFETY: posted messages to a live window.
    unsafe {
        let _ = PostMessageW(Some(window), WM_KEYDOWN, WPARAM(VK_ESCAPE), down);
        let _ = PostMessageW(Some(window), WM_KEYUP, WPARAM(VK_ESCAPE), up);
    }
}

/// Posts an Up arrow press and release: in an empty message box it starts
/// editing the account's last message.
pub fn press_up(window: HWND) {
    const VK_UP: usize = 0x26;
    let down = LPARAM(1 | (0x48 << 16) | (1 << 24));
    let up = LPARAM(1 | (0x48 << 16) | (1 << 24) | (1 << 30) | (1 << 31));
    // SAFETY: posted messages to a live window.
    unsafe {
        let _ = PostMessageW(Some(window), WM_KEYDOWN, WPARAM(VK_UP), down);
        let _ = PostMessageW(Some(window), WM_KEYUP, WPARAM(VK_UP), up);
    }
}

/// Posts a press and release of the key `vk`, whose scan code is `scan`.
pub fn press_key(window: HWND, vk: usize, scan: isize) {
    let down = LPARAM(1 | (scan << 16));
    let up = LPARAM(1 | (scan << 16) | (1 << 30) | (1 << 31));
    // SAFETY: posted messages to a live window.
    unsafe {
        let _ = PostMessageW(Some(window), WM_KEYDOWN, WPARAM(vk), down);
        let _ = PostMessageW(Some(window), WM_KEYUP, WPARAM(vk), up);
    }
}

/// Posts a press of the key `vk` with Ctrl held, as Phoenix sees it: the
/// host's test input reads Ctrl as down while its event is set (see
/// native/host/src/test_input.rs). The real keyboard is never used.
pub fn press_with_control(pid: u32, window: HWND, vk: usize, scan: isize) -> Result {
    press_holding("Control", pid, window, vk, scan)
}

/// As [`press_with_control`], with Shift held.
pub fn press_with_shift(pid: u32, window: HWND, vk: usize, scan: isize) -> Result {
    press_holding("Shift", pid, window, vk, scan)
}

/// Posts a press of the key `vk` while the test Phoenix reads `held`
/// (`Control` or `Shift`) as down.
fn press_holding(held: &str, pid: u32, window: HWND, vk: usize, scan: isize) -> Result {
    let _held = Told::new(held, pid)?;
    thread::sleep(Duration::from_millis(100));
    press_key(window, vk, scan);
    thread::sleep(Duration::from_millis(500));
    Ok(())
}

/// One of the events the test Phoenix's host goes by for its keys (see
/// native/host/src/test_input.rs), set until dropped.
struct Told(windows::Win32::Foundation::HANDLE);

impl Told {
    fn new(event: &str, pid: u32) -> Result<Self> {
        use windows::{
            Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent},
            core::HSTRING,
        };
        let name = HSTRING::from(format!("Local\\ProtonCordTest{event}-{pid}"));
        // SAFETY: opens a named event of the test Phoenix, to set it.
        unsafe {
            let told = OpenEventW(EVENT_MODIFY_STATE, false, &name)
                .map(Self)
                .map_err(|error| format!("the test Phoenix cannot be told {event}: {error}"))?;
            let _ = SetEvent(told.0);
            Ok(told)
        }
    }
}

impl Drop for Told {
    fn drop(&mut self) {
        // SAFETY: the event was opened for this and is used by nothing else.
        unsafe {
            let _ = windows::Win32::System::Threading::ResetEvent(self.0);
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// Posts a press of the key `vk` while the window's own thread reads each
/// key of `held` as down from Windows: its key state, which `GetKeyState`
/// answers from, set through this thread's input attached to it. Nothing
/// of the test's tells the host a key is held, as [`press_with_control`]
/// does, only that Windows is to be asked: what reads the key is what reads
/// a keyboard's. The state is that of the test desktop's threads; the real
/// keyboard is not used or changed.
pub fn press_with_key_state(window: HWND, held: &[usize], vk: usize, scan: isize) -> Result {
    use windows::Win32::{
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState},
    };
    // SAFETY: queries and settings of this thread's and the window's
    // thread's shared key state, and posted messages to a live window.
    unsafe {
        let mut pid = 0;
        let (ui, me) = (GetWindowThreadProcessId(window, Some(&mut pid)), GetCurrentThreadId());
        let _asked = Told::new("WindowsKeys", pid)?;
        if !AttachThreadInput(me, ui, true).as_bool() {
            return Err("the test's input could not be attached to the window's thread".into());
        }
        let set = |down: bool| -> Result {
            let mut state = [0u8; 256];
            GetKeyboardState(&mut state).map_err(|error| format!("the key state cannot be read: {error}"))?;
            for &key in held {
                state[key & 0xff] = if down { 0x80 } else { 0 };
            }
            SetKeyboardState(&state).map_err(|error| format!("the key state cannot be set: {error}"))
        };
        let pressed = set(true).map(|()| {
            thread::sleep(Duration::from_millis(100));
            press_key(window, vk, scan);
            thread::sleep(Duration::from_millis(500));
        });
        let _ = set(false);
        let _ = AttachThreadInput(me, ui, false);
        pressed
    }
}

/// Has the test Phoenix's host do an input method's part with `text`, of
/// at most eight UTF-16 units: it leaves the text in the window's input
/// context as a finished composition and tells the window (see
/// native/host/src/test_input.rs). The real keyboard is never used.
pub fn compose(window: HWND, text: &str) -> Result {
    use windows::{Win32::UI::WindowsAndMessaging::RegisterWindowMessageW, core::w};
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.is_empty() || units.len() > 8 || units.contains(&0) {
        return Err(format!("{text:?} is not one to eight UTF-16 units"));
    }
    let packed = |units: &[u16]| units.iter().enumerate().fold(0u64, |word, (at, &unit)| word | (u64::from(unit) << (16 * at)));
    let (low, high) = (packed(&units[..units.len().min(4)]), packed(units.get(4..).unwrap_or_default()));
    // SAFETY: a registered message posted to a live window.
    unsafe {
        let message = RegisterWindowMessageW(w!("ProtonCordTestCompose"));
        PostMessageW(Some(window), message, WPARAM(low as usize), LPARAM(high as isize))
            .map_err(|error| format!("the text to compose could not be posted: {error}"))
    }
}

/// Holds Shift down, or lets it go, as Phoenix sees it: the host's test
/// input reads Shift as down while its event is set, and a posted Shift
/// press or release tells Phoenix the modifiers changed. The real keyboard
/// is never used.
pub fn hold_shift(pid: u32, window: HWND, down: bool) -> Result {
    use windows::{
        Win32::{
            Foundation::CloseHandle,
            System::Threading::{EVENT_MODIFY_STATE, OpenEventW, ResetEvent, SetEvent},
        },
        core::HSTRING,
    };
    const VK_SHIFT: usize = 0x10;
    const SCAN: isize = 0x2A;
    let name = HSTRING::from(format!("Local\\ProtonCordTestShift-{pid}"));
    // SAFETY: opens a named event of the test Phoenix for setting.
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &name) }
        .map_err(|error| format!("the test Phoenix cannot be told Shift is held: {error}"))?;
    // SAFETY: the event was opened above and is closed below; posted
    // messages to a live window.
    unsafe {
        if down {
            let _ = SetEvent(event);
            let _ = PostMessageW(Some(window), WM_KEYDOWN, WPARAM(VK_SHIFT), LPARAM(1 | (SCAN << 16)));
        } else {
            let _ = ResetEvent(event);
            let _ = PostMessageW(Some(window), WM_KEYUP, WPARAM(VK_SHIFT), LPARAM(1 | (SCAN << 16) | (1 << 30) | (1 << 31)));
        }
        let _ = CloseHandle(event);
    }
    thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// The window's title.
pub fn title(window: HWND) -> String {
    let mut text = [0u16; 512];
    // SAFETY: the buffer is writable for its length.
    let length = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(window, &mut text) };
    String::from_utf16_lossy(&text[..length.max(0) as usize])
}

/// The surfaces plugins show over `window` (`protoncord.overlay`): the
/// host's layered windows Phoenix's window owns, the topmost first.
pub fn overlays(window: HWND) -> Vec<HWND> {
    struct Search {
        owner: HWND,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn visit(candidate: HWND, state: LPARAM) -> BOOL {
        // SAFETY: state points at the Search below for this call.
        let search = unsafe { &mut *(state.0 as *mut Search) };
        let mut class = [0u16; 64];
        // SAFETY: read-only queries of a window EnumWindows supplied.
        unsafe {
            if GetWindow(candidate, GW_OWNER).ok() != Some(search.owner) || !IsWindowVisible(candidate).as_bool() {
                return BOOL(1);
            }
            let length = GetClassNameW(candidate, &mut class);
            if String::from_utf16_lossy(&class[..length.max(0) as usize]) == "ProtonnCordOverlay" {
                search.found.push(candidate);
            }
        }
        BOOL(1)
    }
    let mut search = Search { owner: window, found: Vec::new() };
    // SAFETY: the callback only uses `search` during this call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.found
}

/// A surface's pixels as Windows shows them, BGRA rows from the top, with
/// where it stands on the screen.
fn surface_pixels(surface: HWND) -> Option<(RECT, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::CreateDIBSection;
    let mut rect = RECT::default();
    // SAFETY: GDI objects are created, used and released within this call;
    // the DIB's bits are read while it is alive.
    unsafe {
        GetWindowRect(surface, &mut rect).ok()?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let memory = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(memory);
            return None;
        };
        let previous = SelectObject(memory, bitmap.into());
        // Windows keeps a layered window's pixels itself: only a copy as
        // composed has them, over black and without their alpha.
        let printed = PrintWindow(surface, memory, RENDER_FULL_CONTENT).as_bool();
        let pixels = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize).to_vec();
        SelectObject(memory, previous);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        printed.then_some((rect, pixels))
    }
}

/// Lays the plugin surfaces over `window` onto its capture, as the screen
/// shows them: Windows draws them in a window of their own, which
/// `PrintWindow` of Phoenix's window leaves out.
fn add_surfaces(window: HWND, at: RECT, capture: &mut Capture) {
    for surface in overlays(window).into_iter().rev() {
        let Some((rect, pixels)) = surface_pixels(surface) else { continue };
        let width = rect.right - rect.left;
        for y in 0..rect.bottom - rect.top {
            let cy = rect.top - at.top + y;
            if cy < 0 || cy >= capture.height {
                continue;
            }
            for x in 0..width {
                let cx = rect.left - at.left + x;
                if cx < 0 || cx >= capture.width {
                    continue;
                }
                let from = ((y * width + x) * 4) as usize;
                // What is not the black it was composed over is the surface's.
                if pixels[from..from + 3] != [0, 0, 0] {
                    let to = ((cy * capture.width + cx) * 4) as usize;
                    capture.pixels[to..to + 3].copy_from_slice(&pixels[from..from + 3]);
                }
            }
        }
    }
}

/// The surface over `window` at a point of a capture, the topmost there,
/// with the point in the surface's own pixels.
pub fn surface_at(window: HWND, x: i32, y: i32) -> Option<(HWND, i32, i32)> {
    let mut at = RECT::default();
    // SAFETY: a read-only query of a live window.
    unsafe { GetWindowRect(window, &mut at).ok()? };
    let (sx, sy) = (at.left + x, at.top + y);
    overlays(window).into_iter().find_map(|surface| {
        let mut rect = RECT::default();
        // SAFETY: as above.
        unsafe { GetWindowRect(surface, &mut rect).ok()? };
        (sx >= rect.left && sx < rect.right && sy >= rect.top && sy < rect.bottom)
            .then_some((surface, sx - rect.left, sy - rect.top))
    })
}

/// Where a plugin surface over `window` is, in the pixels of a capture of
/// the window: its left, top, right and bottom.
pub fn surface_rect(window: HWND, surface: HWND) -> Option<(i32, i32, i32, i32)> {
    let (mut at, mut rect) = (RECT::default(), RECT::default());
    // SAFETY: read-only queries of live windows.
    unsafe {
        GetWindowRect(window, &mut at).ok()?;
        GetWindowRect(surface, &mut rect).ok()?;
    }
    Some((rect.left - at.left, rect.top - at.top, rect.right - at.left, rect.bottom - at.top))
}

/// Posts a click to the plugin surface at a point of a capture of
/// `window`; false when no surface is there.
pub fn click_surface(window: HWND, x: i32, y: i32) -> bool {
    let Some((surface, sx, sy)) = surface_at(window, x, y) else { return false };
    let position = LPARAM(((sy as isize) << 16) | (sx as isize & 0xffff));
    // SAFETY: posted messages to a live window.
    unsafe {
        let _ = PostMessageW(Some(surface), WM_MOUSEMOVE, WPARAM(0), position);
        thread::sleep(Duration::from_millis(50));
        let _ = PostMessageW(Some(surface), WM_LBUTTONDOWN, WPARAM(1), position);
        let _ = PostMessageW(Some(surface), WM_LBUTTONUP, WPARAM(0), position);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_with_a_wide_gap_has_parts() {
        let word = |text: &str, x: i32, right: i32| Line { text: text.to_owned(), x, y: 10, right, bottom: 26 };
        let read = parts(&[word("1", 0, 6), word("on", 11, 28), word("2", 53, 60), word("columns", 65, 120)]);
        let seen: Vec<_> = read.iter().map(|part| (part.text.as_str(), part.x, part.right)).collect();
        assert_eq!(seen, [("1 on", 0, 28), ("2 columns", 53, 120)]);
        assert!(parts(&[word("one", 0, 20), word("line", 25, 50)]).is_empty());
    }

    #[test]
    fn zooms_a_part_blending_its_pixels() {
        // Three pixels in a row: black, white, black; the middle and right
        // ones are the part zoomed.
        let capture = Capture {
            width: 3,
            height: 1,
            pixels: [[0, 0, 0, 255], [255, 255, 255, 255], [0, 0, 0, 255]].concat(),
        };
        let part = zoomed(&capture, (1, 0, 3, 1), 2).unwrap();
        assert_eq!((part.width, part.height), (4, 2));
        let reds: Vec<u8> = (0..4).map(|x| part.pixel(x, 0)[0]).collect();
        assert_eq!(reds, [255, 191, 64, 0]);
        assert!(zoomed(&capture, (5, 0, 9, 1), 2).is_none());
    }
}
