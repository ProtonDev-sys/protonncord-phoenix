//! What plugins ask the host to do on the desktop for them: read and write
//! the clipboard, show a window of text, ask for a line of text, save or read a
//! file. A plugin has no window, clipboard or file access of its own; the
//! plugin API checks what each plugin was approved for before coming here.
//!
//! Nothing a plugin passes becomes a command line, HTML or an RTF control
//! word. A link it opens must be a web link (`is_web_link`).

use std::{
    fmt::Write as _,
    fs,
    io::{Read, Write},
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::{FreeLibrary, GlobalFree, HWND, LPARAM},
        Graphics::{Gdi::*, GdiPlus as gdip},
        Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData},
            LibraryLoader::{GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            SystemServices::SS_OWNERDRAW,
            Threading::GetCurrentThreadId,
        },
        UI::{
            Controls::{
                DRAWITEMSTRUCT,
                Dialogs::{
                    GetOpenFileNameW, GetSaveFileNameW, OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
                    OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
                },
            },
            Input::KeyboardAndMouse::SetFocus,
            Shell::{IUnknown_AtomicRelease, SHCreateMemStream},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
use zeroize::Zeroizing;

/// The most clipboard text handed to a plugin, in UTF-16 units.
const MAX_CLIPBOARD: usize = 64 * 1024;
const CF_UNICODETEXT: u32 = 13;
/// The most an image shown in a dialog may hold.
const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 4 * 1024 * 1024;
const MAX_SEGMENTS: usize = 4096;
/// The first of a dialog's own buttons; Close is Windows' own 2.
const FIRST_BUTTON: u16 = 10;

/// The clipboard's text, if it holds any.
pub(crate) fn clipboard_text() -> Option<Zeroizing<String>> {
    // SAFETY: the clipboard is open for the length of this copy; the text's
    // allocation is locked and its length bounded before it is read.
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let text = (|| {
            if handle.is_null() {
                return None;
            }
            let count = (GlobalSize(handle) / size_of::<u16>()).min(MAX_CLIPBOARD);
            let data = GlobalLock(handle).cast::<u16>();
            if data.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(data, count);
            let text = data
                .iter()
                .position(|&unit| unit == 0)
                .and_then(|end| String::from_utf16(&data[..end]).ok())
                .map(Zeroizing::new);
            GlobalUnlock(handle);
            text
        })();
        CloseClipboard();
        text
    }
}

/// Whether `url` is a web link a plugin may open: `http` or `https`, a
/// host, at most `MAX_LINK` bytes, and no spaces, quotes or control
/// characters.
pub(crate) fn is_web_link(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    let Some(rest) = rest else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    url.len() <= protoncord_phoenix_api::MAX_LINK
        && !host.is_empty()
        && !host.starts_with(['@', ':', '.'])
        && !url.chars().any(|character| character.is_control() || character.is_whitespace() || matches!(character, '"' | '<' | '>' | '\\'))
}

/// Opens a web link in the user's browser. Under the open probe
/// (`PROTONCORD_PROBE_OPEN`) it is only reported, as Phoenix's own opens
/// are, and no browser starts. Whether it was handed to Windows.
pub(crate) fn open_link(url: &str) -> bool {
    if !is_web_link(url) {
        return false;
    }
    if std::env::var_os("PROTONCORD_PROBE_OPEN").is_some() {
        crate::probe_open::report("open", url);
        return true;
    }
    let wide = |text: &str| text.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let result = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            null(),
            null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    // Above 32 is success.
    result as usize > 32
}

/// Puts `text` on the clipboard, owned by `owner` (Phoenix's window: the
/// clipboard keeps no text set without one). Whether it was put there.
pub(crate) fn set_clipboard_text(owner: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the allocation is filled while locked and handed to the
    // clipboard, which owns it from then on; on failure it is freed here.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, wide.len() * size_of::<u16>());
        if memory.is_null() {
            return false;
        }
        let data = GlobalLock(memory).cast::<u16>();
        if data.is_null() {
            GlobalFree(memory);
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), data, wide.len());
        GlobalUnlock(memory);
        // Another program may hold the clipboard for a moment.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(owner) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !opened {
            GlobalFree(memory);
            return false;
        }
        let set = EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT, memory).is_null();
        CloseClipboard();
        if !set {
            GlobalFree(memory);
        }
        set
    }
}

fn system32(program: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join(program)
}

/// Opens `file` in Notepad: Windows' own, whatever else is called that.
pub(crate) fn edit(file: &Path) -> std::io::Result<()> {
    Command::new(system32("notepad.exe"))
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// A file's bytes, if it is a plain file no larger than `max`. `Ok(None)`
/// when there is no such file; `Err(true)` when it is too large.
pub(crate) fn read(path: &Path, max: u64) -> Result<Option<Vec<u8>>, bool> {
    // A link could lead anywhere, whatever folder it sits in.
    let plain = |path: &Path| {
        path.symlink_metadata().map(|data| data.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
    };
    for folder in path.ancestors().skip(1) {
        match plain(folder) {
            Ok(true) => {}
            Ok(false) => return Err(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(false),
        }
    }
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(false),
    };
    let data = file.metadata().map_err(|_| false)?;
    if !data.is_file() || !plain(path).unwrap_or(false) {
        return Err(false);
    }
    if data.len() > max {
        return Err(true);
    }
    let mut bytes = Vec::with_capacity(data.len() as usize);
    file.take(max + 1).read_to_end(&mut bytes).map_err(|_| false)?;
    if bytes.len() as u64 > max {
        return Err(true);
    }
    Ok(Some(bytes))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Appends `text` to RTF as text and nothing else.
fn literal(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\line "),
            '\t' => out.push_str("\\tab "),
            '\\' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            '\r' => (),
            c if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {
                out.push_str("\\u-3?")
            }
            c => {
                for &mut unit in c.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{}?", unit as i16);
                }
            }
        }
    }
}

fn rtf(text: &str, markdown: bool) -> Zeroizing<Vec<u8>> {
    use crate::overlay::{Mark, marked_runs};
    let mut out = String::from(r"{\rtf1\ansi\uc1{\fonttbl{\f0 Segoe UI;}{\f1 Consolas;}}\f0\fs20 ");
    // Paired formatting only. Everything else goes through `literal`.
    let runs = if markdown { marked_runs(text) } else { vec![(Mark::default(), text)] };
    for (mark, run) in runs {
        if mark == Mark::default() {
            literal(&mut out, run);
            continue;
        }
        out.push('{');
        for (set, word) in [(mark.bold, "\\b"), (mark.italic, "\\i"), (mark.struck, "\\strike"), (mark.code, "\\f1")] {
            if set {
                out.push_str(word);
            }
        }
        out.push(' ');
        literal(&mut out, run);
        out.push('}');
    }
    out.push_str("}\0");
    Zeroizing::new(out.into_bytes())
}

/// A picture, decoded: top-down, opaque BGRX for a 32-bit Windows DIB.
struct Image {
    width: u32,
    height: u32,
    pixels: Zeroizing<Vec<u32>>,
}

fn dimensions(w: u32, h: u32) -> Option<(u32, u32)> {
    ((1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) && w * h <= MAX_PIXELS)
        .then_some((w, h))
}

type Encoded = (u32, u32, Zeroizing<Vec<u8>>);

fn png_crc(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < table.len() {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb88320
                } else {
                    crc >> 1
                };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    !bytes.iter().fold(u32::MAX, |crc, &b| {
        (crc >> 8) ^ TABLE[usize::from(crc as u8 ^ b)]
    })
}

fn png(bytes: &[u8]) -> Option<Encoded> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    let mut rest = bytes.strip_prefix(SIGNATURE)?;
    let mut clean = Zeroizing::new(Vec::with_capacity(bytes.len()));
    clean.extend_from_slice(SIGNATURE);
    let mut size = None;
    let mut has_data = false;
    for index in 0..MAX_SEGMENTS {
        let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let (chunk, tail) = rest.split_at_checked(len.checked_add(12)?)?;
        let kind = &chunk[4..8];
        let tagged = &chunk[4..chunk.len() - 4];
        let checksum = u32::from_be_bytes(chunk[chunk.len() - 4..].try_into().ok()?);
        // GDI+ can report success on a damaged IDAT and return blank pixels.
        if png_crc(tagged) != checksum {
            return None;
        }
        match kind {
            b"IHDR" if index == 0 && len == 13 => {
                if !matches!(
                    (chunk[16], chunk[17]),
                    (1 | 2 | 4 | 8, 0 | 3) | (8, 2 | 4 | 6)
                ) || chunk[18..20] != [0, 0]
                    || chunk[20] > 1
                {
                    return None;
                }
                let w = u32::from_be_bytes(chunk[8..12].try_into().ok()?);
                let h = u32::from_be_bytes(chunk[12..16].try_into().ok()?);
                size = Some(dimensions(w, h)?);
            }
            _ if size.is_none() => return None,
            b"IDAT" => has_data |= len > 0,
            b"PLTE" if !has_data && len <= 768 => {}
            b"tRNS" if !has_data && len <= 256 => {}
            b"IEND" if has_data && len == 0 && tail.is_empty() => {
                clean.extend_from_slice(chunk);
                let (w, h) = size?;
                return Some((w, h, clean));
            }
            b"acTL" | b"fcTL" | b"fdAT" | b"tRNS" => return None,
            // Drop ancillary metadata, including compressed profiles and text.
            _ if kind[0].is_ascii_lowercase() => {
                rest = tail;
                continue;
            }
            _ => return None,
        }
        clean.extend_from_slice(chunk);
        rest = tail;
    }
    None
}

fn jpeg(bytes: &[u8]) -> Option<Encoded> {
    let mut rest = bytes.strip_prefix(&[0xff, 0xd8])?;
    let mut clean = Zeroizing::new(Vec::with_capacity(bytes.len()));
    clean.extend_from_slice(&[0xff, 0xd8]);
    let mut size = None;
    for _ in 0..MAX_SEGMENTS {
        let [0xff, marker, hi, lo, ..] = *rest else {
            return None;
        };
        let len = usize::from(u16::from_be_bytes([hi, lo]));
        if len < 2 {
            return None;
        }
        let (segment, tail) = rest.split_at_checked(2 + len)?;
        match marker {
            0xe0..=0xef | 0xfe => {
                // Profiles, thumbnails, comments and other application metadata.
                rest = tail;
                continue;
            }
            0xc0 if size.is_none() => {
                let [8, h1, h2, w1, w2, components @ (1 | 3), table @ ..] = &segment[4..] else {
                    return None;
                };
                if table.len() != usize::from(*components) * 3 {
                    return None;
                }
                size = Some(dimensions(
                    u16::from_be_bytes([*w1, *w2]).into(),
                    u16::from_be_bytes([*h1, *h2]).into(),
                )?);
            }
            0xc4 | 0xdb | 0xdd => {} // Huffman/quantization tables and restart interval
            0xda => {
                let (w, h) = size?;
                let scan = tail.strip_suffix(&[0xff, 0xd9])?;
                // A single baseline scan may contain stuffed FF or restart markers.
                // Reject additional frame/scan headers before the decoder sees them.
                if scan.is_empty()
                    || scan.last() == Some(&0xff)
                    || scan
                        .windows(2)
                        .any(|p| p[0] == 0xff && !matches!(p[1], 0 | 0xd0..=0xd7 | 0xff))
                {
                    return None;
                }
                clean.extend_from_slice(rest);
                return Some((w, h, clean));
            }
            _ => return None,
        }
        clean.extend_from_slice(segment);
        rest = tail;
    }
    None
}

struct Decoder(usize);
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the token GDI+ gave at startup.
        unsafe { gdip::GdiplusShutdown(self.0) }
    }
}

struct Stream(*mut core::ffi::c_void);
impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the stream this owns, released once.
        unsafe { IUnknown_AtomicRelease(&mut self.0) }
    }
}

struct Bitmap(*mut gdip::GpBitmap);
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: the bitmap this owns, disposed of once.
        unsafe {
            gdip::GdipDisposeImage(self.0.cast());
        }
    }
}

/// Decodes a PNG or JPEG with Windows' own codecs and no others. The
/// plugin's bytes are untrusted: the decoder is only ever given a copy
/// that was checked chunk by chunk and stripped to a single plain image of
/// bounded size, and what it decodes is validated whole before it is used.
fn decode(bytes: &[u8]) -> Option<Image> {
    decode_premultiplied(bytes).map(on_white)
}

/// Premultiplied colour over white, for the opaque DIB.
fn on_white(mut image: Image) -> Image {
    for pixel in image.pixels.iter_mut() {
        let [b, g, r, a] = pixel.to_le_bytes();
        let white = 255 - a;
        *pixel = u32::from_le_bytes([b.saturating_add(white), g.saturating_add(white), r.saturating_add(white), 0]);
    }
    image
}

/// A PNG or JPEG of at most `MAX_IMAGE_BYTES`, as [`decode`] reads it, with
/// its alpha kept: premultiplied BGRA pixels, `0xAARRGGBB` each.
pub(crate) fn decode_with_alpha(bytes: &[u8]) -> Option<(u32, u32, Vec<u32>)> {
    let image = decode_premultiplied(bytes)?;
    Some((image.width, image.height, image.pixels.to_vec()))
}

fn decode_premultiplied(bytes: &[u8]) -> Option<Image> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let (expected_width, expected_height, bytes) = png(bytes).or_else(|| jpeg(bytes))?;
    // SAFETY: GDI+ and its in-memory stream outlive the bitmap; each is
    // released by its guard, in reverse order, on every return.
    unsafe {
        let startup = gdip::GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: 1,
            ..Default::default()
        };
        let mut token = 0;
        if gdip::GdiplusStartup(&mut token, &startup, null_mut()) != gdip::Ok {
            return None;
        }
        let _decoder = Decoder(token);
        let stream = Stream(SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32));
        let mut raw = null_mut();
        if stream.0.is_null() || gdip::GdipCreateBitmapFromStream(stream.0, &mut raw) != gdip::Ok {
            return None;
        }
        let bitmap = Bitmap(raw);
        let (mut width, mut height) = (0, 0);
        if gdip::GdipGetImageWidth(raw.cast(), &mut width) != gdip::Ok
            || gdip::GdipGetImageHeight(raw.cast(), &mut height) != gdip::Ok
            || (width, height) != (expected_width, expected_height)
            || gdip::GdipImageForceValidation(raw.cast()) != gdip::Ok
        {
            return None;
        }
        let mut pixels = Zeroizing::new(vec![0u32; (width * height) as usize]);
        // PixelFormat32bppPARGB from GdiplusPixelformats.h.
        const FORMAT: i32 =
            (11 | (32 << 8) | gdip::PixelFormatGDI | gdip::PixelFormatAlpha | gdip::PixelFormatPAlpha) as i32;
        let rect = gdip::Rect { X: 0, Y: 0, Width: width as i32, Height: height as i32 };
        let mut data = gdip::BitmapData {
            Width: width,
            Height: height,
            Stride: (4 * width) as i32,
            PixelFormat: FORMAT,
            Scan0: pixels.as_mut_ptr().cast(),
            Reserved: 0,
        };
        let flags = (gdip::ImageLockModeRead | gdip::ImageLockModeUserInputBuf) as u32;
        if gdip::GdipBitmapLockBits(bitmap.0, &rect, flags, FORMAT, &mut data) != gdip::Ok
            || gdip::GdipBitmapUnlockBits(bitmap.0, &mut data) != gdip::Ok
        {
            return None;
        }
        Some(Image { width, height, pixels })
    }
}

fn dword(buffer: &mut Vec<u16>, value: u32) {
    buffer.extend([value as u16, (value >> 16) as u16]);
}

fn control(buffer: &mut Vec<u16>, style: u32, rect: [u16; 4], id: u16, class: &str, text: &str) {
    if buffer.len() % 2 != 0 {
        buffer.push(0);
    }
    dword(buffer, style | WS_CHILD | WS_VISIBLE);
    dword(buffer, 0);
    buffer.extend(rect);
    buffer.push(id);
    buffer.extend(wide(class));
    buffer.extend(wide(text));
    buffer.push(0);
}

/// A dialog template: a text box, an image under it if there is one, and a
/// row of buttons ending in Close.
fn template(title: &str, buttons: &[&str], entry: bool, image: bool) -> Vec<u32> {
    let mut buffer = Vec::new();
    let height = if entry { 64 } else { 212 };
    dword(
        &mut buffer,
        WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_CENTER | DS_MODALFRAME | DS_SETFONT) as u32,
    );
    dword(&mut buffer, 0);
    buffer.extend([buttons.len() as u16 + 2 + u16::from(image), 0, 0, 378, height, 0, 0]);
    buffer.extend(wide(title));
    buffer.push(10);
    buffer.extend(wide("Segoe UI"));
    let style = if entry {
        ES_AUTOHSCROLL as u32
    } else {
        (ES_READONLY | ES_MULTILINE | ES_AUTOVSCROLL) as u32 | WS_VSCROLL
    };
    control(
        &mut buffer,
        style | WS_BORDER | WS_TABSTOP,
        [7, 8, 364, if image { 34 } else { height - 38 }],
        100,
        if entry { "EDIT" } else { "RICHEDIT50W" },
        "",
    );
    if image {
        control(&mut buffer, SS_OWNERDRAW, [7, 46, 364, height - 76], 101, "STATIC", "Image preview");
    }
    let ids = (FIRST_BUTTON..).zip(buttons.iter().copied());
    for (place, (id, label)) in ids.chain(std::iter::once((2, "Close"))).enumerate() {
        control(&mut buffer, WS_TABSTOP, [7 + 72 * place as u16, height - 24, 68, 17], id, "BUTTON", label);
    }
    if buffer.len() % 2 != 0 {
        buffer.push(0);
    }
    buffer.chunks_exact(2).map(|pair| u32::from(pair[0]) | (u32::from(pair[1]) << 16)).collect()
}

struct View<'a> {
    content: &'a [u8],
    image: Option<&'a Image>,
    active: &'a dyn Fn() -> bool,
    buttons: usize,
    /// What was typed, for a dialog that asks.
    entry: Option<Zeroizing<Vec<u16>>>,
}

/// How a dialog ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// It was no longer wanted: `active` said so.
    Invalidated,
    Closed,
    /// The button at this place.
    Button(usize),
}

// Apart from IDCANCEL (Close and Escape) and the buttons.
const INVALIDATED: isize = -3;
const TOO_LONG: isize = -2;

fn draw_image(item: &DRAWITEMSTRUCT, image: &Image) {
    let area = item.rcItem;
    let (w, h) = (image.width as i32, image.height as i32);
    let scale = (f64::from(area.right - area.left) / f64::from(w))
        .min(f64::from(area.bottom - area.top) / f64::from(h))
        .min(1.0);
    let dx = (f64::from(w) * scale).round().max(1.0) as i32;
    let dy = (f64::from(h) * scale).round().max(1.0) as i32;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: WM_DRAWITEM lends its DC and rectangle for this call; the
    // decoder produced exactly w*h pixels, which outlive the painting.
    unsafe {
        FillRect(item.hDC, &area, GetSysColorBrush(COLOR_WINDOW));
        let saved = SaveDC(item.hDC);
        if saved != 0 {
            SetStretchBltMode(item.hDC, HALFTONE);
            SetBrushOrgEx(item.hDC, 0, 0, null_mut());
        }
        StretchDIBits(
            item.hDC,
            area.left + (area.right - area.left - dx) / 2,
            area.top + (area.bottom - area.top - dy) / 2,
            dx,
            dy,
            0,
            0,
            w,
            h,
            image.pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        if saved != 0 {
            RestoreDC(item.hDC, saved);
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: usize, lp: isize) -> isize {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `DialogBoxIndirectParamW` runs the modal loop on the
        // caller's thread; initialization installs the caller's `View`,
        // which outlives the dialog.
        unsafe {
            if message == WM_INITDIALOG {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp);
            }
            let view = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut View<'_>;
            if view.is_null() {
                return 0;
            }
            // Only shared borrows across calls into Win32, which may come
            // back into this procedure.
            match message {
                WM_INITDIALOG => {
                    if !((*view).active)() {
                        EndDialog(hwnd, INVALIDATED);
                        return 1;
                    }
                    if SetTimer(hwnd, 1, 450, None) == 0 {
                        EndDialog(hwnd, -1);
                        return 1;
                    }
                    if (*view).entry.is_none() {
                        const EM_SETTEXTEX: u32 = WM_USER + 97;
                        const EM_AUTOURLDETECT: u32 = WM_USER + 91;
                        SendDlgItemMessageW(hwnd, 100, EM_AUTOURLDETECT, 0, 0);
                        let set_text = [0u32, 65001]; // SETTEXTEX { ST_DEFAULT, CP_UTF8 }
                        SendDlgItemMessageW(
                            hwnd,
                            100,
                            EM_SETTEXTEX,
                            set_text.as_ptr() as usize,
                            (*view).content.as_ptr() as isize,
                        );
                        // Close takes the focus: the text box would select
                        // all its text and scroll to the end.
                        SetFocus(GetDlgItem(hwnd, 2));
                        return 0;
                    }
                    1
                }
                WM_DRAWITEM if wp == 101 && lp != 0 => {
                    if !((*view).active)() {
                        EndDialog(hwnd, INVALIDATED);
                    } else if let Some(image) = (*view).image {
                        draw_image(&*(lp as *const DRAWITEMSTRUCT), image);
                    }
                    1
                }
                WM_TIMER if !((*view).active)() => {
                    EndDialog(hwnd, INVALIDATED);
                    1
                }
                WM_CLOSE => {
                    EndDialog(hwnd, 2);
                    1
                }
                WM_COMMAND => {
                    let id = (wp & 0xffff) as u16;
                    let button = id >= FIRST_BUTTON && usize::from(id - FIRST_BUTTON) < (*view).buttons;
                    if id != 2 && !button {
                        return 0;
                    }
                    if button && !((*view).active)() {
                        EndDialog(hwnd, INVALIDATED);
                        return 1;
                    }
                    if button && (*view).entry.is_some() {
                        let mut input = Zeroizing::new(vec![0u16; MAX_LINE + 2]);
                        let n = GetDlgItemTextW(hwnd, 100, input.as_mut_ptr(), input.len() as i32);
                        if n as usize >= input.len() - 1 {
                            EndDialog(hwnd, TOO_LONG);
                            return 1;
                        }
                        input.truncate(n as usize);
                        (*view).entry = Some(input);
                    }
                    EndDialog(hwnd, id as isize);
                    1
                }
                WM_NCDESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    0
                }
                _ => 0,
            }
        }
    }))
    .unwrap_or_else(|_| {
        // SAFETY: the dialog this procedure was called for.
        unsafe {
            EndDialog(hwnd, -1);
        }
        1
    })
}

fn run(title: &str, buttons: &[&str], view: &mut View<'_>) -> Result<Outcome, &'static str> {
    let template = template(title, buttons, view.entry.is_some(), view.image.is_some());
    // SAFETY: the template is DWORD-aligned with every control and string
    // inline; the dialog and its procedure are done before the template and
    // the view go out of scope.
    let id = unsafe {
        DialogBoxIndirectParamW(
            GetModuleHandleW(null()),
            template.as_ptr().cast(),
            null_mut(),
            Some(procedure),
            view as *mut _ as isize,
        )
    };
    match id {
        INVALIDATED => Ok(Outcome::Invalidated),
        2 => Ok(Outcome::Closed),
        TOO_LONG => Err("the text is too long"),
        id if id >= FIRST_BUTTON as isize && ((id - FIRST_BUTTON as isize) as usize) < buttons.len() => {
            Ok(Outcome::Button((id - FIRST_BUTTON as isize) as usize))
        }
        _ => Err("the window could not open"),
    }
}

/// Why a dialog was not shown.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The picture is not one Windows can show.
    Image,
    Failed(&'static str),
}

/// A plugin's window by its title, and whose it is.
pub(crate) struct Titled<'a> {
    /// What the plugin calls it, which may be nothing.
    pub(crate) title: &'a str,
    pub(crate) plugin: &'a str,
}

impl Titled<'_> {
    /// Both on one line, as a window of Windows' own is headed.
    pub(crate) fn whole(&self) -> String {
        let Self { title, plugin } = self;
        if title.is_empty() { format!("{plugin} (plugin)") } else { format!("{title} - {plugin} (plugin)") }
    }
}

/// `image` at half its size until halving it again would leave it less than
/// `side` on its longer side: drawn much smaller than it is, most of its
/// pixels would be passed over.
fn halved(mut image: Image, side: u32) -> Image {
    while image.width.max(image.height) / 2 >= side && image.width.min(image.height) >= 2 {
        let (width, height) = (image.width / 2, image.height / 2);
        let at = |x: u32, y: u32| image.pixels[(y * image.width + x) as usize].to_le_bytes();
        let mut pixels = Zeroizing::new(Vec::with_capacity((width * height) as usize));
        for y in 0..height {
            for x in 0..width {
                let four = [at(2 * x, 2 * y), at(2 * x + 1, 2 * y), at(2 * x, 2 * y + 1), at(2 * x + 1, 2 * y + 1)];
                let mean = |channel: usize| (four.iter().map(|pixel| u32::from(pixel[channel])).sum::<u32>() / 4) as u8;
                pixels.push(u32::from_le_bytes([mean(0), mean(1), mean(2), mean(3)]));
            }
        }
        image = Image { width, height, pixels };
    }
    image
}

/// Shows a plugin's window: read-only text with buttons under it, over
/// Phoenix's window, and waits for it to close. `active` is asked about
/// twice a second and before a button counts; once it says no, the window
/// closes. Where Phoenix's window cannot show it, it is a dialog of Windows'
/// own ([`dialog`]).
pub(crate) fn show(
    whose: &Titled<'_>,
    body: &str,
    markdown: bool,
    buttons: &[&str],
    image: Option<&[u8]>,
    active: &dyn Fn() -> bool,
) -> Result<Outcome, Refused> {
    let picture = match image {
        Some(bytes) => {
            // As many pixels as the widest window has for it, at any scale.
            let image = halved(decode_premultiplied(bytes).ok_or(Refused::Image)?, 1024);
            Some(crate::overlay::Picture { width: image.width, height: image.height, pixels: image.pixels.to_vec() })
        }
        None => None,
    };
    if !active() {
        return Ok(Outcome::Invalidated);
    }
    match crate::overlay::show_text(whose, body, markdown, buttons, picture, active) {
        Some(outcome) => Ok(outcome),
        None => dialog(&whose.whole(), body, markdown, buttons, image, active),
    }
}

/// [`show`] as a dialog of Windows' own, in a window by itself.
pub(crate) fn dialog(
    title: &str,
    body: &str,
    markdown: bool,
    buttons: &[&str],
    image: Option<&[u8]>,
    active: &dyn Fn() -> bool,
) -> Result<Outcome, Refused> {
    let image = match image {
        Some(bytes) => Some(decode(bytes).ok_or(Refused::Image)?),
        None => None,
    };
    // SAFETY: only Windows' own Rich Edit library is loaded, and released
    // after every control that uses it has closed.
    let module = unsafe { LoadLibraryExW(w!("Msftedit.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(Refused::Failed("Windows Rich Edit is unavailable"));
    }
    struct Library(windows_sys::Win32::Foundation::HMODULE);
    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: the module this loaded.
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
    let _library = Library(module);
    let content = rtf(body, markdown);
    run(
        title,
        buttons,
        &mut View { content: &content, image: image.as_ref(), active, buttons: buttons.len(), entry: None },
    )
    .map_err(Refused::Failed)
}

/// The most a line of text asked for may be, in UTF-16 units.
const MAX_LINE: usize = 1022;

/// Asks for one line of text in a plugin's window, with a button labelled
/// `accept`. `None` when the user closed the window instead, or it was no
/// longer wanted. As [`show`], it is a dialog of Windows' own where it has
/// to be.
pub(crate) fn ask(
    whose: &Titled<'_>,
    accept: &str,
    active: &dyn Fn() -> bool,
) -> Result<Option<Zeroizing<String>>, &'static str> {
    if !active() {
        return Ok(None);
    }
    match crate::overlay::ask_for_text(whose, accept, active) {
        Some(Some(text)) if text.encode_utf16().count() > MAX_LINE => Err("the text is too long"),
        Some(text) => Ok(text.map(Zeroizing::new)),
        None => ask_dialog(&whose.whole(), accept, active),
    }
}

/// [`ask`] as a dialog of Windows' own.
fn ask_dialog(title: &str, accept: &str, active: &dyn Fn() -> bool) -> Result<Option<Zeroizing<String>>, &'static str> {
    let mut view = View { content: &[], image: None, active, buttons: 1, entry: Some(Zeroizing::new(Vec::new())) };
    if run(title, &[accept], &mut view)? != Outcome::Button(0) || !active() {
        return Ok(None);
    }
    let typed = view.entry.take().unwrap_or_default();
    String::from_utf16(&typed).map(|text| Some(Zeroizing::new(text))).map_err(|_| "the text is not valid")
}

/// A file name the plugin suggests, as one Windows accepts: no folders, no
/// reserved characters or names, an extension of letters and digits.
pub(crate) fn file_name(suggested: &str) -> Option<(String, String)> {
    let name = suggested.trim();
    let (stem, extension) = name.rsplit_once('.')?;
    // What Windows runs when it is opened is not a plugin's to hand out.
    const RUNS: [&str; 26] = [
        "exe", "com", "scr", "pif", "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "msi", "msp",
        "lnk", "url", "hta", "cpl", "dll", "jar", "reg", "scf", "inf", "msc", "appx",
    ];
    if RUNS.iter().any(|runs| extension.eq_ignore_ascii_case(runs)) {
        return None;
    }
    let reserved = ["CON", "PRN", "AUX", "NUL"];
    let device = |stem: &str| {
        let upper = stem.to_ascii_uppercase();
        reserved.contains(&upper.as_str())
            || (upper.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.as_bytes()[3].is_ascii_digit())
    };
    (!stem.is_empty()
        && name.len() <= 200
        && (1..=10).contains(&extension.len())
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && !name.chars().any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
        && !stem.ends_with([' ', '.'])
        && !device(stem.split('.').next().unwrap_or(stem)))
    .then(|| (name.to_owned(), extension.to_ascii_lowercase()))
}

/// Closes the file dialog of the thread that opened it, once it is no
/// longer wanted.
fn close_when_unwanted(thread: u32, active: &(dyn Fn() -> bool + Sync), done: &AtomicBool) {
    unsafe extern "system" fn close(window: HWND, _: LPARAM) -> i32 {
        // SAFETY: a window handle the enumeration just produced.
        unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
        1
    }
    while !done.load(Ordering::Acquire) {
        if !active() {
            // SAFETY: plain call; the callback takes no state.
            unsafe { EnumThreadWindows(thread, Some(close), 0) };
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Lets the user choose where to save `bytes`, starting from the suggested
/// name. The file keeps the suggested extension, whatever was typed, and is
/// marked as coming from the internet, so Windows warns before running it.
/// `Ok(false)` when the user chose nowhere.
pub(crate) fn save(
    name: &str,
    extension: &str,
    bytes: &[u8],
    active: &(dyn Fn() -> bool + Sync),
) -> Result<bool, &'static str> {
    let mut chosen = vec![0u16; 2048];
    for (slot, unit) in chosen.iter_mut().zip(name.encode_utf16()) {
        *slot = unit;
    }
    let filter: Vec<u16> =
        format!("{} file (*.{extension})\0*.{extension}\0\0", extension.to_ascii_uppercase()).encode_utf16().collect();
    let default_extension = wide(extension);
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: chosen.as_mut_ptr(),
        nMaxFile: chosen.len() as u32,
        lpstrDefExt: default_extension.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_OVERWRITEPROMPT
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_DONTADDTORECENT
            | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !active() {
        return Ok(false);
    }
    let done = AtomicBool::new(false);
    // SAFETY: plain call.
    let thread = unsafe { GetCurrentThreadId() };
    let picked = std::thread::scope(|scope| {
        scope.spawn(|| close_when_unwanted(thread, active, &done));
        // SAFETY: every pointer in `dialog` outlives the call.
        let picked = unsafe { GetSaveFileNameW(&mut dialog) } != 0;
        done.store(true, Ordering::Release);
        picked
    });
    if !picked || !active() {
        return Ok(false);
    }
    let end = chosen.iter().position(|&unit| unit == 0).unwrap_or(0);
    let mut path = PathBuf::from(std::ffi::OsString::from_wide(&chosen[..end]));
    // Whatever was typed, the file is of the kind the dialog said.
    if !path.extension().is_some_and(|typed| typed.eq_ignore_ascii_case(extension)) {
        let mut name = path.file_name().ok_or("no file name was chosen")?.to_owned();
        name.push(".");
        name.push(extension);
        path.set_file_name(name);
    }
    let folder = path.parent().ok_or("no folder was chosen")?;
    let temporary = folder.join(format!(".protonncord-{}-{thread}.tmp", std::process::id()));
    let written = (|| {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Mark of the Web, zone 3: the internet.
        let mut mark = temporary.clone().into_os_string();
        mark.push(":Zone.Identifier");
        let _ = fs::write(mark, b"[ZoneTransfer]\r\nZoneId=3\r\n");
        fs::rename(&temporary, &path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return Err("the file could not be saved there");
    }
    Ok(true)
}

/// A sound file the user chose with Windows' Open dialog.
pub(crate) struct Chosen {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
}

/// Why a chosen sound file was not taken.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotChosen {
    /// The user closed the dialog, or the plugin no longer wants it.
    Cancelled,
    /// Larger than the limit, or not a sound file.
    Invalid,
    Failed(&'static str),
}

/// Lets the user choose a sound file (MP3, WAV, Ogg, FLAC or M4A) of at
/// most `max` bytes, and reads it. What it holds must be a sound file
/// (`protoncord_phoenix_api::sound_kind`), whatever its name says.
pub(crate) fn open_sound(max: u64, active: &(dyn Fn() -> bool + Sync)) -> Result<Chosen, NotChosen> {
    let mut chosen = vec![0u16; 2048];
    let filter: Vec<u16> = "Sound files (*.mp3, *.wav, *.ogg, *.flac, *.m4a)\0*.mp3;*.wav;*.ogg;*.flac;*.m4a\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: chosen.as_mut_ptr(),
        nMaxFile: chosen.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_DONTADDTORECENT
            | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !active() {
        return Err(NotChosen::Cancelled);
    }
    let done = AtomicBool::new(false);
    // SAFETY: plain call.
    let thread = unsafe { GetCurrentThreadId() };
    let picked = std::thread::scope(|scope| {
        scope.spawn(|| close_when_unwanted(thread, active, &done));
        // SAFETY: every pointer in `dialog` outlives the call.
        let picked = unsafe { GetOpenFileNameW(&mut dialog) } != 0;
        done.store(true, Ordering::Release);
        picked
    });
    if !picked || !active() {
        return Err(NotChosen::Cancelled);
    }
    let end = chosen.iter().position(|&unit| unit == 0).unwrap_or(0);
    let path = PathBuf::from(std::ffi::OsString::from_wide(&chosen[..end]));
    let name =
        path.file_name().and_then(|name| name.to_str()).ok_or(NotChosen::Failed("the file has no name"))?.to_owned();
    let bytes = read_sound(&path, max)?;
    Ok(Chosen { name, bytes })
}

/// The sound file at `path`, if it is one and no larger than `max`.
fn read_sound(path: &Path, max: u64) -> Result<Vec<u8>, NotChosen> {
    let file = fs::File::open(path).map_err(|_| NotChosen::Failed("the file cannot be opened"))?;
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(|_| NotChosen::Failed("the file cannot be read"))?;
    if bytes.len() as u64 > max || protoncord_phoenix_api::sound_kind(&bytes).is_none() {
        return Err(NotChosen::Invalid);
    }
    Ok(bytes)
}

/// Runs `run` on a thread of a desktop nobody sees: dialogs opened there
/// are real, and never on the user's screen.
#[cfg(test)]
pub(crate) fn on_a_hidden_desktop<T: Send>(run: impl FnOnce() -> T + Send) -> T {
    use windows_sys::Win32::System::StationsAndDesktops::{CreateDesktopW, SetThreadDesktop};
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                // SAFETY: a new desktop for this new thread, which has
                // no windows yet. The handle lives as long as the tests.
                unsafe {
                    const GENERIC_ALL: u32 = 0x1000_0000;
                    let desktop =
                        CreateDesktopW(w!("ProtonnCordHostUnitTests"), null(), null(), 0, GENERIC_ALL, null());
                    assert!(!desktop.is_null() && SetThreadDesktop(desktop) != 0);
                }
                run()
            })
            .join()
            .unwrap()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_links_are_opened() {
        for good in ["https://lens.google.com/uploadbyurl?url=https%3A%2F%2Fa.b%2Fc.png", "http://example.com", "https://a.b/#x"] {
            assert!(is_web_link(good), "{good}");
        }
        for bad in [
            "",
            "file:///C:/Windows/System32/calc.exe",
            "C:\\Windows\\notepad.exe",
            "javascript:alert(1)",
            "https://",
            "https:///path",
            "https://@evil",
            "https://a.b/ c",
            "https://a.b/\"c",
            "https://a.b/\nc",
            "ms-settings:privacy",
        ] {
            assert!(!is_web_link(bad), "{bad}");
        }
        assert!(!is_web_link(&format!("https://a.b/{}", "x".repeat(protoncord_phoenix_api::MAX_LINK))));
    }

    // A 2x1 RGBA PNG: one opaque red pixel, one transparent blue one.
    const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 6, 0, 0, 0,
        244, 34, 127, 138, 0, 0, 0, 20, 73, 68, 65, 84, 120, 1, 1, 9, 0, 246, 255, 0, 255, 0, 0, 255, 0, 0, 255,
        0, 14, 250, 2, 254, 86, 162, 14, 26, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    #[test]
    fn text_from_a_plugin_cannot_make_rtf_groups_or_controls() {
        let bytes = rtf(r"**Bold** {\field{\*\fldinst HYPERLINK file}}", true);
        let shown = std::str::from_utf8(&bytes).unwrap();
        assert!(shown.contains(r"{\b Bold}") && shown.contains(r"\{\\field\{\\*\\fldinst"));
        let plain = rtf("**unformatted**", false);
        assert!(std::str::from_utf8(&plain).unwrap().contains("**unformatted**"));
    }

    #[test]
    fn a_window_is_headed_by_its_title_and_whose_it_is() {
        assert_eq!(Titled { title: "History", plugin: "MessageLogger" }.whole(), "History - MessageLogger (plugin)");
        assert_eq!(Titled { title: "", plugin: "MessageLogger" }.whole(), "MessageLogger (plugin)");
    }

    #[test]
    fn a_large_picture_is_halved_until_it_is_near_the_size_it_is_drawn() {
        let image = Image { width: 5, height: 4, pixels: Zeroizing::new((0..20).map(|at| 0x0101_0101 * at).collect()) };
        let half = halved(image, 2);
        // The first four are 0, 1, 5 and 6; the odd column is left out.
        assert_eq!((half.width, half.height, half.pixels[0]), (2, 2, 0x0303_0303));
        assert_eq!(half.pixels.len(), 4);
        let image = Image { width: 3, height: 3, pixels: Zeroizing::new(vec![7; 9]) };
        assert_eq!(halved(image, 2).width, 3);
    }

    #[test]
    fn pictures_are_decoded_within_bounds_or_not_at_all() {
        let image = decode(PNG).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(&**image.pixels, &[0xff0000, 0xffffff]);
        let mut gray = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
        gray.extend([1; 64]); // unit quantization table
        gray.extend([0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        for table in [0, 0x10] {
            // one zero coefficient and end-of-block
            gray.extend([0xff, 0xc4, 0, 20, table, 1]);
            gray.extend([0; 16]);
        }
        gray.extend([0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 0x3f, 0xff, 0xd9]);
        let jpeg_image = decode(&gray).unwrap();
        assert_eq!((jpeg_image.width, jpeg_image.height), (1, 1));
        assert_eq!(&**jpeg_image.pixels, &[0x808080]);

        assert!(decode(b"not a picture").is_none());
        assert!(decode(b"<svg/>").is_none());
        assert!(decode(&PNG[..PNG.len() - 1]).is_none());
        assert!(decode(&PNG[..PNG.len() - 20]).is_none());
        let mut corrupt = PNG.to_vec();
        corrupt[41..61].fill(0); // IDAT cannot inflate
        assert!(decode(&corrupt).is_none());
        let mut sized = PNG.to_vec();
        for (w, h) in [(0u32, 1u32), (4097, 1), (4096, 4096), (u32::MAX, u32::MAX)] {
            sized[16..20].copy_from_slice(&w.to_be_bytes());
            sized[20..24].copy_from_slice(&h.to_be_bytes());
            let checksum = png_crc(&sized[12..29]);
            sized[29..33].copy_from_slice(&checksum.to_be_bytes());
            assert!(png(&sized).is_none());
        }
        let mut large = PNG.to_vec();
        large.resize(MAX_IMAGE_BYTES + 1, 0);
        assert!(decode(&large).is_none());
        // Animation, and a second frame hidden in a JPEG's scan.
        let chunk = |kind: &[u8; 4], data: &[u8]| {
            let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
            chunk.extend(kind);
            chunk.extend(data);
            chunk.extend(png_crc(&chunk[4..]).to_be_bytes());
            chunk
        };
        let mut animated = PNG.to_vec();
        animated.splice(33..33, chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
        assert!(png(&animated).is_none());
        let mut second_frame = gray.clone();
        second_frame.splice(second_frame.len() - 2..second_frame.len() - 2, [0xff, 0xc0]);
        assert!(jpeg(&second_frame).is_none());
        // What the decoder is given holds none of the file's metadata.
        let mut noted = PNG.to_vec();
        noted.splice(33..33, chunk(b"tEXt", b"k=note"));
        assert_eq!(png(&noted).unwrap().2.as_slice(), PNG);
    }

    #[test]
    fn a_picture_is_drawn_centred_in_a_memory_dc() {
        let image = Image { width: 2, height: 2, pixels: Zeroizing::new(vec![0xff0000, 0x00ff00, 0x0000ff, 0]) };
        // A 6x4 surface in memory: no window is opened.
        // SAFETY: every GDI object made here is selected out and deleted.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            assert!(!dc.is_null());
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 6,
                    biHeight: -4,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let surface = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!surface.is_null());
            let old = SelectObject(dc, surface);
            let mut item = DRAWITEMSTRUCT { hDC: dc, ..Default::default() };
            item.rcItem.right = 6;
            item.rcItem.bottom = 4;
            draw_image(&item, &image);
            let colors = [GetPixel(dc, 2, 1), GetPixel(dc, 3, 1), GetPixel(dc, 2, 2), GetPixel(dc, 3, 2)];
            SelectObject(dc, old);
            DeleteObject(surface);
            DeleteDC(dc);
            // COLORREF keeps red in its lowest byte.
            assert_eq!(colors, [0x0000ff, 0x00ff00, 0xff0000, 0]);
        }
    }

    /// This thread's dialog, once it is open.
    fn open_dialog() -> HWND {
        unsafe extern "system" fn first(window: HWND, found: LPARAM) -> i32 {
            // SAFETY: `found` is the slot the caller below lends.
            unsafe { *(found as *mut HWND) = window };
            0
        }
        let mut found: HWND = null_mut();
        // SAFETY: the callback writes the one slot it is given.
        unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(first), &raw mut found as LPARAM) };
        found
    }

    #[test]
    fn a_dialog_reports_the_button_pressed_and_closes_when_no_longer_wanted() {
        on_a_hidden_desktop(|| {
            // Asked once as it opens, then about twice a second: the second
            // time, press what a user would.
            let press = |command: usize| {
                let asked = std::cell::Cell::new(0);
                move || {
                    asked.set(asked.get() + 1);
                    if asked.get() == 2 {
                        // SAFETY: posts to this thread's own dialog.
                        unsafe { PostMessageW(open_dialog(), WM_COMMAND, command, 0) };
                    }
                    true
                }
            };
            let buttons = ["Older", "Newer"];
            assert_eq!(dialog("History", "**Hello** there", true, &buttons, None, &press(11)), Ok(Outcome::Button(1)));
            assert_eq!(dialog("History", "Hello", false, &buttons, Some(PNG), &press(10)), Ok(Outcome::Button(0)));
            // Where Phoenix has no window, a plugin's is one of Windows'.
            let whose = Titled { title: "History", plugin: "MessageLogger" };
            assert_eq!(show(&whose, "Hello", false, &buttons, None, &press(2)), Ok(Outcome::Closed));
            // A command that is none of its buttons presses nothing.
            let asked = std::cell::Cell::new(0);
            let stray = || {
                asked.set(asked.get() + 1);
                if asked.get() == 2 {
                    // SAFETY: posts to this thread's own dialog.
                    unsafe { PostMessageW(open_dialog(), WM_COMMAND, 12, 0) };
                }
                asked.get() < 3
            };
            assert_eq!(dialog("History", "Hello", false, &buttons, None, &stray), Ok(Outcome::Invalidated));
            assert_eq!(show(&whose, "Hello", false, &[], Some(b"<svg/>"), &|| true), Err(Refused::Image));
            assert_eq!(show(&whose, "Hello", false, &[], None, &|| false), Ok(Outcome::Invalidated));

            let asked = std::cell::Cell::new(0);
            let types = || {
                asked.set(asked.get() + 1);
                if asked.get() == 2 {
                    let typed = wide("a passphrase");
                    // SAFETY: this thread's own dialog and its text box.
                    unsafe {
                        SetDlgItemTextW(open_dialog(), 100, typed.as_ptr());
                        PostMessageW(open_dialog(), WM_COMMAND, 10, 0);
                    }
                }
                true
            };
            assert_eq!(ask_dialog("Unlock", "Unlock", &types).unwrap().as_deref().map(String::as_str), Some("a passphrase"));
            assert_eq!(ask_dialog("Unlock", "Unlock", &press(2)), Ok(None));
            assert_eq!(ask(&whose, "Unlock", &|| false), Ok(None));
        });
    }

    #[test]
    fn suggested_file_names_are_plain_names_with_an_extension() {
        assert_eq!(file_name("report.bin"), Some(("report.bin".into(), "bin".into())));
        assert_eq!(file_name(" photo.final.PNG "), Some(("photo.final.PNG".into(), "png".into())));
        for bad in ["", "noextension", ".bin", "a/b.bin", r"a\b.bin", r"C:\x.bin", "x.bin:stream", "CON.bin",
            "com1.txt", "x.b!n", "x.", "trailing .bin", "x\n.bin", "x.verylongextension", "setup.exe", "run.LNK"]
        {
            assert_eq!(file_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn files_are_read_whole_within_their_limit_and_never_through_links() {
        let root = std::env::temp_dir().join(format!("protoncord-desktop-read-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("folder")).unwrap();
        let file = root.join("folder").join("file.bin");
        fs::write(&file, b"twelve bytes").unwrap();
        assert_eq!(read(&file, 12), Ok(Some(b"twelve bytes".to_vec())));
        assert_eq!(read(&file, 11), Err(true));
        assert_eq!(read(&root.join("folder").join("missing.bin"), 12), Ok(None));
        assert_eq!(read(&root.join("missing").join("file.bin"), 12), Ok(None));
        assert_eq!(read(&root.join("folder"), 12), Err(false));
        // A junction into the folder is a way round the list of what may be read.
        let link = root.join("link");
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(root.join("folder"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if made {
            assert_eq!(read(&link.join("file.bin"), 12), Err(false));
            let _ = fs::remove_dir(&link);
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
