//! Electron-compatible PCAF files. A PCEM-authenticated descriptor commits to
//! the ordered ciphertexts. Only complete, verified bundles yield file bytes.
use super::{Error, Result, aes_open, decode_fixed, encode, snowflake};
use aes_gcm::{Aes256Gcm, KeyInit, aead::AeadInPlace};
use hkdf::Hkdf;
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub const LIMIT: usize = 500 * 1024 * 1024;
pub const MAX_FILES: usize = 10;
pub const DETACHED_MIME: &str = "application/vnd.protonn-cord.secure-message";
/// The name of the file that holds the text of a message too long for its
/// envelope.
pub const DETACHED_NAME: &str = "message.txt";

/// What the body of a message starts with whose text is one of its files.
pub const DETACHED_BODY: &str = "PCET1:";
const META_LIMIT: usize = 8192;
const ROOT: &[u8] = b"ProtonnCord/SecureMessaging/v1/attachment-root\0";
const KDF: &[u8] = b"ProtonnCord/SecureMessaging/v1/attachment-kdf\0";

#[derive(Clone, Copy)]
pub struct File<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub data: &'a [u8],
    pub spoiler: bool,
}

/// What opens one file of a bundle (see [`Bundle::sealed`]).
pub struct Sealed {
    pub key: Zeroizing<[u8; 32]>,
    pub nonce: [u8; 12],
    pub aad: String,
}

/// A file's description from its encrypted metadata, without its bytes.
pub struct FileInfo {
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub spoiler: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<f64>,
    pub waveform: Option<String>,
    pub description: Option<String>,
}

/// Opens `blob`, an AES-256-GCM ciphertext with its 16-byte tag at the end,
/// in place: on success `blob` holds the plaintext. A large file is never
/// copied. On failure `blob` is cleared.
pub fn open_in_place(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], blob: &mut Vec<u8>) -> Result<()> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| Error::Format)?;
    if blob.len() < 16 {
        blob.clear();
        return Err(Error::Format);
    }
    let opened = cipher.decrypt_in_place(&(*nonce).into(), aad, blob);
    if opened.is_err() {
        zeroize::Zeroize::zeroize(blob);
        blob.clear();
        return Err(Error::Authentication);
    }
    Ok(())
}

pub struct OpenFile {
    pub name: String,
    pub mime: String,
    pub data: Zeroizing<Vec<u8>>,
    pub spoiler: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<f64>,
    pub waveform: Option<String>,
    pub description: Option<String>,
}

fn valid_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    ((1..=32_768).contains(&width) && (1..=32_768).contains(&height)).then_some((width, height))
}

/// A big-endian number of at most 8 bytes.
fn number(bytes: &[u8]) -> usize {
    usize::try_from(bytes.iter().fold(0u64, |n, &byte| (n << 8) | u64::from(byte))).unwrap_or(usize::MAX)
}

/// The boxes of ISO media data, as `(type, body)`. A box whose size is 0
/// ("to the end") or runs past the data ends with the data: a file may be
/// given by its first bytes only.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let kind: [u8; 4] = data.get(4..8)?.try_into().ok()?;
        let (header, size) = match number(data.get(..4)?) {
            0 => (8, usize::MAX),
            // Size 1: a 64-bit size follows the type, unless the data ends first.
            1 => data.get(8..16).map_or((data.len(), usize::MAX), |large| (16, number(large))),
            size => (8, size),
        };
        if size < header {
            return None;
        }
        let end = size.min(data.len());
        let body = data.get(header..end)?;
        data = &data[end..];
        Some((kind, body))
    })
}

/// The body of the first `kind` box in `data`.
fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(found, _)| found == kind).map(|(_, body)| body)
}

/// The major and compatible brands of the `ftyp` box an ISO media file starts with.
fn ftyp(bytes: &[u8]) -> Option<([u8; 4], &[[u8; 4]])> {
    let (kind, body) = boxes(bytes).next()?;
    let major: [u8; 4] = body.get(..4)?.try_into().ok()?;
    // A 4-byte minor version comes between them.
    (&kind == b"ftyp").then(|| (major, body.get(8..).unwrap_or_default().as_chunks::<4>().0))
}

/// Photos in an ISO media container, which would otherwise be taken for a movie.
fn iso_image_mime(bytes: &[u8]) -> Option<&'static str> {
    let (major, compatible) = ftyp(bytes)?;
    let has = |brand: &[u8; 4]| compatible.contains(brand);
    match &major {
        b"avif" | b"avis" => Some("image/avif"),
        b"heic" | b"heix" => Some("image/heic"),
        // The generic HEIF brand: the compatible brands name the codec.
        b"mif1" if has(b"avif") || has(b"avis") => Some("image/avif"),
        b"mif1" if has(b"heic") || has(b"heix") => Some("image/heic"),
        b"mif1" => Some("image/heif"),
        _ => None,
    }
}

/// The type of an ISO media file (MP4, MOV, M4A, HEIF or AVIF) from its
/// brands. The host types uploads and the plugin types opened files with it,
/// so the type a file is sealed with is the one it is shown as.
pub fn iso_media_mime(bytes: &[u8]) -> Option<&'static str> {
    let (major, _) = ftyp(bytes)?;
    Some(iso_image_mime(bytes).unwrap_or(match &major {
        b"M4A " | b"M4B " => "audio/mp4",
        b"qt  " => "video/quicktime",
        _ => "video/mp4",
    }))
}

/// A HEIF or AVIF picture's `(width, height)` as shown: its primary item's
/// size, turned by that item's rotation. iPhone photos list their tiles' and
/// thumbnail's sizes before it. A file whose primary item cannot be followed
/// is taken to be its largest size.
fn heif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // `meta` is a full box: a version and flags come before its children.
    let meta = child(bytes, b"meta")?.get(4..)?;
    let iprp = child(meta, b"iprp")?;
    let ipco = child(iprp, b"ipco")?;
    let shown = primary_item(meta).and_then(|item| {
        let indices = boxes(iprp)
            .filter(|(kind, _)| kind == b"ipma")
            .find_map(|(_, ipma)| properties(ipma, item))?;
        let (mut size, mut turned) = (None, false);
        // Indices count `ipco`'s children from 1.
        for (kind, body) in indices.filter_map(|index| boxes(ipco).nth(index.checked_sub(1)?)) {
            match &kind {
                b"ispe" => size = size.or(ispe(body)),
                // Angles 1 and 3 are quarter turns.
                b"irot" => turned = body.first().is_some_and(|angle| angle & 1 == 1),
                _ => {}
            }
        }
        size.map(|(width, height)| if turned { (height, width) } else { (width, height) })
    });
    shown.or_else(|| {
        boxes(ipco)
            .filter(|(kind, _)| kind == b"ispe")
            .filter_map(|(_, body)| ispe(body))
            .max_by_key(|&(width, height)| u64::from(width) * u64::from(height))
    })
}

/// The ID `pitm` gives the primary item: 16 bits in version 0, 32 in version 1.
fn primary_item(meta: &[u8]) -> Option<usize> {
    let pitm = child(meta, b"pitm")?;
    match pitm.first()? {
        0 => pitm.get(4..6).map(number),
        1 => pitm.get(4..8).map(number),
        _ => None,
    }
}

/// The `ipco` indices of the properties `ipma` gives `item`. Item IDs are 16
/// bits before version 1. An index is 7 bits, or 15 with flag 1, under a bit
/// that marks the property essential.
fn properties(ipma: &[u8], item: usize) -> Option<impl Iterator<Item = usize>> {
    let id_len = if *ipma.first()? < 1 { 2 } else { 4 };
    let index_len = if ipma.get(3)? & 1 == 1 { 2 } else { 1 };
    let mut entries = ipma.get(8..)?;
    for _ in 0..number(ipma.get(4..8)?) {
        let (id, rest) = entries.split_at_checked(id_len)?;
        let (count, rest) = rest.split_first()?;
        let (indices, rest) = rest.split_at_checked(usize::from(*count) * index_len)?;
        if number(id) == item {
            let essential: usize = 1 << (8 * index_len - 1);
            return Some(indices.chunks_exact(index_len).map(move |index| number(index) & !essential));
        }
        entries = rest;
    }
    None
}

/// The size an `ispe` property gives, after its version and flags.
fn ispe(body: &[u8]) -> Option<(u32, u32)> {
    let side = |at: usize| Some(u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?));
    valid_dimensions(side(4)?, side(8)?)
}

/// Extracts `(width, height)` from PNG, GIF, WebP, JPEG, BMP, AVIF or HEIF headers without decoding pixels.
pub fn encoded_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return valid_dimensions(w, h);
    }
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u32::from(u16::from_le_bytes(bytes[6..8].try_into().ok()?));
        let h = u32::from(u16::from_le_bytes(bytes[8..10].try_into().ok()?));
        return valid_dimensions(w, h);
    }
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        if &bytes[12..16] == b"VP8X" {
            let w = 1 + u32::from(bytes[24]) + (u32::from(bytes[25]) << 8) + (u32::from(bytes[26]) << 16);
            let h = 1 + u32::from(bytes[27]) + (u32::from(bytes[28]) << 8) + (u32::from(bytes[29]) << 16);
            return valid_dimensions(w, h);
        }
        if &bytes[12..16] == b"VP8L" && bytes[20] == 0x2f {
            let w = 1 + u32::from(bytes[21]) + ((u32::from(bytes[22] & 0x3f)) << 8);
            let h = 1 + u32::from(bytes[22] >> 6) + (u32::from(bytes[23]) << 2) + ((u32::from(bytes[24] & 0x0f)) << 10);
            return valid_dimensions(w, h);
        }
        if &bytes[12..16] == b"VP8 " && bytes[23..26] == [0x9d, 0x01, 0x2a] {
            let w = u32::from(u16::from_le_bytes(bytes[26..28].try_into().ok()?) & 0x3fff);
            let h = u32::from(u16::from_le_bytes(bytes[28..30].try_into().ok()?) & 0x3fff);
            return valid_dimensions(w, h);
        }
    }
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        let dib_size = u32::from_le_bytes(bytes[14..18].try_into().ok()?);
        if dib_size == 12 {
            let w = u32::from(u16::from_le_bytes(bytes[18..20].try_into().ok()?));
            let h = u32::from(u16::from_le_bytes(bytes[20..22].try_into().ok()?));
            return valid_dimensions(w, h);
        }
        if dib_size >= 40 {
            let w = i32::from_le_bytes(bytes[18..22].try_into().ok()?).unsigned_abs();
            let h = i32::from_le_bytes(bytes[22..26].try_into().ok()?).unsigned_abs();
            return valid_dimensions(w, h);
        }
    }
    if iso_image_mime(bytes).is_some() {
        return heif_dimensions(bytes);
    }
    if bytes.len() >= 4 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        let mut offset = 2usize;
        while offset + 8 < bytes.len() {
            if bytes[offset] != 0xff {
                offset += 1;
                continue;
            }
            while offset < bytes.len() && bytes[offset] == 0xff {
                offset += 1;
            }
            if offset >= bytes.len() {
                break;
            }
            let marker = bytes[offset];
            offset += 1;
            if matches!(marker, 0xd8 | 0xd9 | 0x01 | 0xd0..=0xd7) {
                continue;
            }
            if offset + 2 > bytes.len() {
                break;
            }
            let length = usize::from(u16::from_be_bytes([bytes[offset], bytes[offset + 1]]));
            if length < 2 || offset + length > bytes.len() {
                break;
            }
            if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) && length >= 7 {
                let h = u32::from(u16::from_be_bytes([bytes[offset + 3], bytes[offset + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[offset + 5], bytes[offset + 6]]));
                return valid_dimensions(w, h);
            }
            offset += length;
        }
    }
    None
}

/// Parses display `(width, height)` from an MP4/MOV (`tkhd`) or WebM/MKV
/// (EBML `Tracks -> TrackEntry -> Video -> PixelWidth/PixelHeight`) header.
pub fn encoded_video_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    mp4_dimensions(bytes).or_else(|| webm_dimensions(bytes))
}

/// Parses display `(width, height)` from an ISO BMFF / MP4 `tkhd` box when
/// video dimensions were omitted from PCAF metadata.
fn mp4_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    fn scan(mut slice: &[u8], depth: u8) -> Option<(u32, u32)> {
        if depth > 6 {
            return None;
        }
        while slice.len() >= 8 {
            let mut size = u32::from_be_bytes(slice[0..4].try_into().ok()?) as usize;
            let kind = &slice[4..8];
            let header = if size == 1 {
                if slice.len() < 16 {
                    return None;
                }
                size = usize::try_from(u64::from_be_bytes(slice[8..16].try_into().ok()?)).ok()?;
                16
            } else if size == 0 {
                size = slice.len();
                8
            } else {
                8
            };
            if size < header || size > slice.len() {
                return None;
            }
            let body = &slice[header..size];
            if kind == b"tkhd" {
                let version = *body.first()?;
                let offset = match version {
                    0 => 76,
                    1 => 88,
                    _ => return None,
                };
                if body.len() >= offset + 8 {
                    let w = u32::from_be_bytes(body[offset..offset + 4].try_into().ok()?) >> 16;
                    let h = u32::from_be_bytes(body[offset + 4..offset + 8].try_into().ok()?) >> 16;
                    if valid_dimensions(w, h).is_some() {
                        // A phone can store a landscape frame and turn it for
                        // display. The nine matrix entries precede the size in
                        // both tkhd versions. The axis terms use 16.16 units.
                        let (matrix, _) = body[offset - 36..offset].as_chunks::<4>();
                        let [a, b, c, d] = [0, 1, 3, 4].map(|i| i32::from_be_bytes(matrix[i]));
                        let turned = a == 0 && d == 0
                            && b.unsigned_abs() == 1 << 16 && c.unsigned_abs() == 1 << 16;
                        return Some(if turned { (h, w) } else { (w, h) });
                    }
                }
            } else if matches!(kind, b"moov" | b"trak")
                && let Some(dims) = scan(body, depth + 1)
            {
                return Some(dims);
            }
            slice = &slice[size..];
        }
        None
    }
    scan(bytes, 0)
}

/// Parses `(PixelWidth, PixelHeight)` from a WebM / Matroska EBML header.
fn webm_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || &bytes[0..4] != b"\x1a\x45\xdf\xa3" {
        return None;
    }
    fn read_id(slice: &[u8]) -> Option<(u32, usize)> {
        let first = *slice.first()?;
        let lz = first.leading_zeros() as usize;
        if lz > 3 || slice.len() <= lz {
            return None;
        }
        let mut id = 0u32;
        for &b in &slice[..=lz] {
            id = (id << 8) | u32::from(b);
        }
        Some((id, lz + 1))
    }
    fn read_size(slice: &[u8]) -> Option<(Option<usize>, usize)> {
        let first = *slice.first()?;
        let lz = first.leading_zeros() as usize;
        if lz > 7 || slice.len() <= lz {
            return None;
        }
        let mask = if lz == 7 { 0 } else { (1u8 << (7 - lz)) - 1 };
        let mut val = u64::from(first & mask);
        let all_ones = (1u64 << (7 * (lz + 1))) - 1;
        for &b in &slice[1..=lz] {
            val = (val << 8) | u64::from(b);
        }
        if val == all_ones {
            Some((None, lz + 1))
        } else {
            Some((usize::try_from(val).ok(), lz + 1))
        }
    }
    fn read_uint(slice: &[u8]) -> Option<u32> {
        if slice.is_empty() || slice.len() > 8 {
            return None;
        }
        let mut val = 0u64;
        for &b in slice {
            val = (val << 8) | u64::from(b);
        }
        u32::try_from(val).ok()
    }
    fn parse_video(mut slice: &[u8]) -> Option<(u32, u32)> {
        let mut width = None;
        let mut height = None;
        while !slice.is_empty() {
            let (id, id_len) = read_id(slice)?;
            let (size_opt, size_len) = read_size(&slice[id_len..])?;
            let start = id_len + size_len;
            let len = size_opt?.min(slice.len().saturating_sub(start));
            let body = &slice[start..start + len];
            match id {
                0xB0 => width = read_uint(body),
                0xBA => height = read_uint(body),
                _ => {}
            }
            if let (Some(w), Some(h)) = (width, height) {
                return ((1..=32_768).contains(&w) && (1..=32_768).contains(&h)).then_some((w, h));
            }
            slice = &slice[start + len..];
        }
        None
    }
    fn scan(mut slice: &[u8], depth: u8) -> Option<(u32, u32)> {
        if depth > 5 {
            return None;
        }
        while !slice.is_empty() {
            let (id, id_len) = read_id(slice)?;
            let (size_opt, size_len) = read_size(&slice[id_len..])?;
            let start = id_len + size_len;
            if start > slice.len() {
                return None;
            }
            let (body, rest) = match size_opt {
                Some(len) if start + len <= slice.len() => (&slice[start..start + len], &slice[start + len..]),
                Some(_) => (&slice[start..], &[][..]),
                None => (&slice[start..], &[][..]),
            };
            match id {
                0xE0 => {
                    if let Some(dims) = parse_video(body) {
                        return Some(dims);
                    }
                }
                // Segment, Tracks, TrackEntry
                0x1853_8067 | 0x1654_AE6B | 0xAE => {
                    if let Some(dims) = scan(body, depth + 1) {
                        return Some(dims);
                    }
                }
                _ => {}
            }
            slice = rest;
        }
        None
    }
    scan(&bytes[..bytes.len().min(256 * 1024)], 0)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    v: u8,
    n: String,
    m: String,
    s: usize,
    p: bool,
    d: Option<String>,
    w: Option<u32>,
    h: Option<u32>,
    t: Option<serde_json::Number>,
    #[serde(default)]
    q: Option<String>,
}

/// A displayable leaf filename on Windows. Never use a peer-supplied name as a save path.
pub fn safe_filename(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !name.ends_with([' ', '.'])
        && !name.chars().any(|c| {
            c.is_control()
                || r#"\/:*?"<>|"#.contains(c)
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(device_number)
}

fn device_number(s: &str) -> bool {
    matches!(
        s,
        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
    )
}

impl Metadata {
    fn validate(&self) -> Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        if self.v != 1
            || !safe_filename(&self.n)
            || self.m.len() > 255
            || !self.m.bytes().all(|b| (32..127).contains(&b))
            || !(1..=LIMIT).contains(&self.s)
            || self
                .d
                .as_ref()
                .is_some_and(|s| s.contains('\0') || s.encode_utf16().count() > 1024)
            || self.w.is_some() != self.h.is_some()
            || [self.w, self.h]
                .into_iter()
                .flatten()
                .any(|n| !(1..=32768).contains(&n))
            || self
                .t
                .as_ref()
                .is_some_and(|n| !n.as_f64().is_some_and(|v| (0.0..=604800.0).contains(&v)))
            || self.q.as_deref().is_some_and(|q| {
                q.len() > 344
                    || self.t.is_none()
                    || !self.m.to_ascii_lowercase().starts_with("audio/")
                    || !STANDARD
                        .decode(q)
                        .is_ok_and(|v| (1..=256).contains(&v.len()) && STANDARD.encode(v) == q)
            })
        {
            return Err(Error::Format);
        }
        Ok(())
    }
}

struct Entry {
    digest: [u8; 32],
    size: usize,
    spoiler: bool,
    name: Option<String>,
}

pub struct Bundle {
    id: [u8; 16],
    key: Zeroizing<[u8; 32]>,
    count: usize,
    root: [u8; 32],
    manifest: Option<Vec<Entry>>,
}

fn root(id: &[u8; 16], count: usize, digests: impl Iterator<Item = [u8; 32]>) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(ROOT);
    hash.update(id);
    hash.update((count as u32).to_be_bytes());
    for digest in digests {
        hash.update(digest);
    }
    hash.finalize().into()
}

impl Bundle {
    pub fn id(&self) -> [u8; 16] {
        self.id
    }

    pub fn root_hash(&self) -> [u8; 32] {
        self.root
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn filename(&self, index: usize) -> String {
        format!("pc-{}-{index}.pcaf", encode(self.id))
    }

    fn parse(value: &Value, manifest: bool) -> Result<Self> {
        let parts = value.as_array().ok_or(Error::Format)?;
        if parts.len() != if manifest { 5 } else { 4 } {
            return Err(Error::Format);
        }
        let fixed = |i: usize| parts[i].as_str().ok_or(Error::Format);
        let id = decode_fixed(fixed(0)?)?;
        let key = Zeroizing::new(decode_fixed(fixed(1)?)?);
        let count = parts[2]
            .as_u64()
            .filter(|n| (1..=10).contains(n))
            .ok_or(Error::Format)? as usize;
        let commitment = decode_fixed(fixed(3)?)?;
        let manifest = if manifest {
            let rows = parts[4].as_array().ok_or(Error::Format)?;
            if rows.len() != count || parts[4].to_string().len() > 768 {
                return Err(Error::Format);
            }
            let mut entries = Vec::new();
            let mut total = 0usize;
            for row in rows {
                let cols = row
                    .as_array()
                    .filter(|r| matches!(r.len(), 3 | 4))
                    .ok_or(Error::Format)?;
                let size = cols[2]
                    .as_u64()
                    .filter(|n| (1..=LIMIT as u64).contains(n))
                    .ok_or(Error::Format)? as usize;
                let flags = cols[1].as_u64().filter(|n| *n < 4).ok_or(Error::Format)?;
                total += size;
                if total > LIMIT {
                    return Err(Error::TooLong);
                }
                entries.push(Entry {
                    digest: decode_fixed(cols[0].as_str().ok_or(Error::Format)?)?,
                    size,
                    spoiler: flags & 2 != 0,
                    name: cols
                        .get(3)
                        .map(|v| {
                            v.as_str()
                                .filter(|s| safe_filename(s))
                                .map(str::to_owned)
                                .ok_or(Error::Format)
                        })
                        .transpose()?,
                });
            }
            if root(&id, count, entries.iter().map(|e| e.digest)) != commitment {
                return Err(Error::Authentication);
            }
            Some(entries)
        } else {
            None
        };
        Ok(Self {
            id,
            key,
            count,
            root: commitment,
            manifest,
        })
    }

    fn material(
        &self,
        channel: &str,
        author: &str,
        index: usize,
    ) -> Result<(String, Zeroizing<[u8; 44]>)> {
        if !snowflake(channel) || !snowflake(author) || index >= self.count {
            return Err(Error::Context);
        }
        let aad = format!(
            r#"{{"v":1,"c":"{channel}","s":"{author}","b":"{}","i":{index},"n":{}}}"#,
            encode(self.id),
            self.count
        );
        let mut bits = Zeroizing::new([0; 44]);
        Hkdf::<Sha256>::new(Some(&self.id), &*self.key)
            .expand(&[KDF, aad.as_bytes()].concat(), &mut *bits)
            .map_err(|_| Error::Format)?;
        Ok((aad, bits))
    }

    /// What opens file `index` of the bundle sent by `author` in `channel`:
    /// its AES-256-GCM key and nonce, and the associated data. Lets a host
    /// fetch and open a large file itself; [`Bundle::commits_to`] and
    /// [`Bundle::frame`] check what it opened.
    pub fn sealed(&self, channel: &str, author: &str, index: usize) -> Result<Sealed> {
        let (aad, bits) = self.material(channel, author, index)?;
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&bits[..32]);
        Ok(Sealed {
            key,
            nonce: bits[32..].try_into().map_err(|_| Error::Format)?,
            aad,
        })
    }

    /// Whether the files' ciphertexts, by their SHA-256 in filename order,
    /// are the ones the descriptor commits to.
    pub fn commits_to(&self, digests: &[[u8; 32]]) -> bool {
        digests.len() == self.count && root(&self.id, self.count, digests.iter().copied()) == self.root
    }

    /// Reads file `index`'s description from the start of its plaintext:
    /// `prefix` is its first bytes and `length` the whole plaintext's
    /// length. Returns the description and where the file's bytes start.
    /// `prefix` must hold the whole metadata frame.
    pub fn frame(&self, index: usize, prefix: &[u8], length: usize) -> Result<(FileInfo, usize)> {
        if index >= self.count || prefix.len() > length {
            return Err(Error::Format);
        }
        let meta_length =
            u32::from_be_bytes(prefix.get(..4).ok_or(Error::Format)?.try_into().map_err(|_| Error::Format)?) as usize;
        if !(1..=META_LIMIT).contains(&meta_length) {
            return Err(Error::Format);
        }
        let raw = prefix.get(4..4 + meta_length).ok_or(Error::Format)?;
        let meta: Metadata = serde_json::from_slice(raw).map_err(|_| Error::Format)?;
        meta.validate()?;
        let canonical = serde_json::to_string(&meta).map_err(|_| Error::Format)?;
        let legacy = canonical
            .strip_suffix(",\"q\":null}")
            .map(|before| format!("{before}}}"));
        if raw != canonical.as_bytes() && !legacy.as_ref().is_some_and(|s| s.as_bytes() == raw) {
            return Err(Error::Format);
        }
        let start = 4 + meta_length;
        if length - start != meta.s
            || self.manifest.as_ref().is_some_and(|m| {
                let e = &m[index];
                e.size != meta.s || e.spoiler != meta.p || e.name.as_ref().is_some_and(|n| *n != meta.n)
            })
        {
            return Err(Error::Format);
        }
        Ok((
            FileInfo {
                name: meta.n,
                mime: meta.m,
                size: meta.s,
                spoiler: meta.p,
                width: meta.w,
                height: meta.h,
                duration: meta.t.and_then(|n| n.as_f64()),
                waveform: meta.q,
                description: meta.d,
            },
            start,
        ))
    }

    /// Blobs must already be in authenticated filename order. No partial result is returned.
    pub fn open(&self, channel: &str, author: &str, blobs: &[Vec<u8>]) -> Result<Vec<OpenFile>> {
        if blobs.len() != self.count
            || blobs
                .iter()
                .try_fold(0usize, |sum, b| sum.checked_add(b.len()))
                .is_none_or(|n| n > LIMIT)
            || blobs.iter().any(|b| b.len() < 21)
        {
            return Err(Error::Format);
        }
        let digests = blobs.iter().map(|b| Sha256::digest(b).into());
        if root(&self.id, self.count, digests) != self.root {
            return Err(Error::Authentication);
        }
        let mut files = Vec::new();
        for (index, blob) in blobs.iter().enumerate() {
            let sealed = self.sealed(channel, author, index)?;
            let mut data = aes_open(&*sealed.key, &sealed.nonce, blob, sealed.aad.as_bytes())?;
            let (info, start) = self.frame(index, &data, data.len())?;
            // The file's bytes are moved to the front in place, so a large
            // file is never held twice.
            data.drain(..start);
            files.push(OpenFile {
                name: info.name,
                mime: info.mime,
                data,
                spoiler: info.spoiler,
                width: info.width,
                height: info.height,
                duration: info.duration,
                waveform: info.waveform,
                description: info.description,
            });
        }
        Ok(files)
    }
}

/// Generates fresh material for every bundle, including retries. The first result
/// contains the secret descriptor and must be inside PCEM before transport.
pub fn seal(
    channel: &str,
    author: &str,
    caption: &str,
    files: &[File<'_>],
) -> Result<(Zeroizing<String>, Vec<Vec<u8>>)> {
    if caption.encode_utf16().count() > super::MAX_TEXT {
        return Err(Error::Format);
    }
    let (descriptor, blobs) = seal_bundle(channel, author, files)?;
    Ok((Zeroizing::new(format!("PCEA2:{}", super::json(&(caption, descriptor.fields())))), blobs))
}

/// As [`seal`], for a message whose text is too long for its envelope: the
/// text is sealed as the last file of the bundle, as the Electron client
/// sends one, and readers show it as the message's text.
pub fn seal_detached(
    channel: &str,
    author: &str,
    text: &str,
    files: &[File<'_>],
) -> Result<(Zeroizing<String>, Vec<Vec<u8>>)> {
    let index = files.len();
    let text = File { name: DETACHED_NAME, mime: DETACHED_MIME, data: text.as_bytes(), spoiler: false };
    let files: Vec<File> = files.iter().copied().chain([text]).collect();
    let (descriptor, blobs) = seal_bundle(channel, author, &files)?;
    Ok((Zeroizing::new(format!("{DETACHED_BODY}{}", super::json(&(descriptor.fields(), index)))), blobs))
}

/// What opens a bundle, as its message's body names it.
struct Descriptor {
    id: String,
    key: Zeroizing<String>,
    count: usize,
    root: String,
}

impl Descriptor {
    fn fields(&self) -> (&str, &str, usize, &str) {
        (&self.id, &self.key, self.count, &self.root)
    }
}

fn seal_bundle(channel: &str, author: &str, files: &[File<'_>]) -> Result<(Descriptor, Vec<Vec<u8>>)> {
    if !(1..=MAX_FILES).contains(&files.len()) {
        return Err(Error::Format);
    }
    let mut rng = StdRng::from_os_rng();
    let bundle = Bundle {
        id: rng.random(),
        key: Zeroizing::new(rng.random()),
        count: files.len(),
        root: [0; 32],
        manifest: None,
    };
    let mut blobs = Vec::new();
    let mut remaining = LIMIT;
    for (index, file) in files.iter().enumerate() {
        let dims = if file.mime.to_ascii_lowercase().starts_with("image/") {
            encoded_image_dimensions(file.data)
        } else {
            None
        };
        let meta = Metadata {
            v: 1,
            n: file.name.to_owned(),
            m: file.mime.to_owned(),
            s: file.data.len(),
            p: file.spoiler,
            d: None,
            w: dims.map(|(w, _)| w),
            h: dims.map(|(_, h)| h),
            t: None,
            q: None,
        };
        meta.validate()?;
        let json = Zeroizing::new(serde_json::to_vec(&meta).map_err(|_| Error::Format)?);
        // Length prefix, metadata, file and the 16-byte GCM tag.
        let sealed_size = 4 + json.len() + meta.s + 16;
        remaining = remaining
            .checked_sub(sealed_size)
            .ok_or(Error::TooLong)?;
        let mut frame = Zeroizing::new(Vec::with_capacity(sealed_size));
        frame.extend_from_slice(&(json.len() as u32).to_be_bytes());
        frame.extend_from_slice(&json);
        frame.extend_from_slice(file.data);
        let (aad, material) = bundle.material(channel, author, index)?;
        let cipher = Aes256Gcm::new_from_slice(&material[..32]).map_err(|_| Error::Format)?;
        cipher
            .encrypt_in_place(material[32..].into(), aad.as_bytes(), &mut *frame)
            .map_err(|_| Error::Authentication)?;
        blobs.push(std::mem::take(&mut *frame));
    }
    let root = root(
        &bundle.id,
        bundle.count,
        blobs.iter().map(|b| Sha256::digest(b).into()),
    );
    let descriptor = Descriptor {
        id: encode(bundle.id),
        key: Zeroizing::new(encode(*bundle.key)),
        count: bundle.count,
        root: encode(root),
    };
    Ok((descriptor, blobs))
}

pub struct Content {
    pub text: String,
    pub bundle: Option<Bundle>,
    pub detached: Option<usize>,
    pub stickers: Vec<String>,
}

/// The most stickers a message carries.
pub const MAX_STICKERS: usize = 3;

/// A sticker name a body may carry: one line of at most 100 UTF-16 units.
pub fn sticker_name(name: &str) -> bool {
    !name.is_empty() && name.encode_utf16().count() <= 100 && !name.chars().any(char::is_control)
}

/// Reserved namespaces are never displayed as raw strings, including future versions.
pub fn reserved(s: &str) -> bool {
    ["PCEA", "PCER", "PCET"].iter().any(|p| {
        s.strip_prefix(p).is_some_and(|tail| {
            tail.split_once(':')
                .is_some_and(|(v, _)| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        })
    })
}

pub fn escape_text(s: &str) -> String {
    if reserved(s) {
        format!("PCEA2:{}", super::json(&(s, Value::Null)))
    } else {
        s.to_owned()
    }
}

pub fn parse(s: &str) -> Result<Content> {
    let mut result = Content {
        text: String::new(),
        bundle: None,
        detached: None,
        stickers: Vec::new(),
    };
    if !reserved(s) {
        result.text = s.to_owned();
        return Ok(result);
    }
    let (prefix, body) = s.split_once(':').ok_or(Error::Format)?;
    let rich = matches!(prefix, "PCER1" | "PCER2" | "PCER3");
    let manifest = matches!(prefix, "PCEA3" | "PCER3" | "PCET2");
    let detached = matches!(prefix, "PCET1" | "PCET2");
    let parts = parts(prefix, body)?;
    if !(parts.len() == 2 || parts.len() == 3) || (!detached && (parts.len() == 3) != rich) {
        return Err(Error::Format);
    }
    let descriptor = &parts[usize::from(!detached)];
    if !descriptor.is_null() {
        result.bundle = Some(Bundle::parse(descriptor, manifest)?);
    } else if detached || manifest {
        return Err(Error::Format);
    }
    if detached {
        let count = result.bundle.as_ref().ok_or(Error::Format)?.count;
        result.detached = Some(
            parts[1]
                .as_u64()
                .filter(|n| *n < count as u64)
                .ok_or(Error::Format)? as usize,
        );
    } else {
        result.text = parts[0].as_str().ok_or(Error::Format)?.to_owned();
    }
    if let Some(stickers) = parts.get(2) {
        let rows = stickers
            .as_array()
            .filter(|s| (1..=MAX_STICKERS).contains(&s.len()))
            .ok_or(Error::Format)?;
        let mut ids = std::collections::BTreeSet::new();
        for row in rows {
            let cols = row
                .as_array()
                .filter(|c| c.len() == 3)
                .ok_or(Error::Format)?;
            let id = cols[0]
                .as_str()
                .filter(|s| snowflake(s))
                .ok_or(Error::Format)?;
            let name = cols[1]
                .as_str()
                .filter(|s| sticker_name(s))
                .ok_or(Error::Format)?;
            if !ids.insert(id) || !cols[2].as_u64().is_some_and(|f| (1..=4).contains(&f)) {
                return Err(Error::Format);
            }
            result.stickers.push(name.to_owned());
        }
    }
    Ok(result)
}

/// The plaintext body `body` with its text replaced by `text`, keeping its files
/// and stickers: what an edit of the message seals. Written the way the Electron
/// client writes an edit, so legacy bodies come back in the compact form.
pub fn retext(body: &str, text: &str) -> Result<Zeroizing<String>> {
    if text.encode_utf16().count() > super::MAX_TEXT {
        return Err(Error::TooLong);
    }
    // The text of a detached message is a file of its bundle, not a field.
    if parse(body)?.detached.is_some() {
        return Err(Error::Format);
    }
    let mut kept = if reserved(body) {
        let (prefix, tail) = body.split_once(':').ok_or(Error::Format)?;
        parts(prefix, tail)?
    } else {
        vec![Value::Null, Value::Null]
    };
    if kept.len() == 2 && kept[1].is_null() {
        if text.is_empty() {
            return Err(Error::Format);
        }
        return Ok(Zeroizing::new(escape_text(text)));
    }
    let manifest = kept[1].as_array().is_some_and(|bundle| bundle.len() == 5);
    let prefix = match (kept.len() == 3, manifest) {
        (false, false) => "PCEA2",
        (false, true) => "PCEA3",
        (true, false) => "PCER2",
        (true, true) => "PCER3",
    };
    kept[0] = Value::String(text.to_owned());
    Ok(Zeroizing::new(format!("{prefix}:{}", Value::Array(kept))))
}

/// The fields of the reserved body `body` under `prefix`, in the compact order
/// `[text, bundle, stickers?]` or, for detached text, `[bundle, index, stickers?]`.
fn parts(prefix: &str, body: &str) -> Result<Vec<Value>> {
    let payload: Value = serde_json::from_str(body).map_err(|_| Error::Format)?;
    let rich = matches!(prefix, "PCER1" | "PCER2" | "PCER3");
    let legacy = matches!(prefix, "PCEA1" | "PCER1");
    if !matches!(
        prefix,
        "PCEA1" | "PCEA2" | "PCEA3" | "PCER1" | "PCER2" | "PCER3" | "PCET1" | "PCET2"
    ) {
        return Err(Error::Format);
    }
    if legacy {
        // Reconstruct the original field order to reject extra or duplicate fields.
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct OldBundle {
            i: String,
            k: String,
            c: usize,
            r: String,
        }
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct Sticker {
            i: String,
            n: String,
            f: u8,
        }
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct Old {
            v: u8,
            m: String,
            a: Option<OldBundle>,
            #[serde(skip_serializing_if = "Option::is_none")]
            s: Option<Vec<Sticker>>,
        }
        let old: Old = serde_json::from_str(body).map_err(|_| Error::Format)?;
        if old.v != 1 || old.s.is_some() != rich || super::json(&old) != body {
            return Err(Error::Format);
        }
        let mut values = vec![
            Value::String(old.m),
            old.a
                .map_or(Value::Null, |a| serde_json::json!([a.i, a.k, a.c, a.r])),
        ];
        if let Some(stickers) = old.s {
            values.push(Value::Array(
                stickers
                    .into_iter()
                    .map(|s| serde_json::json!([s.i, s.n, s.f]))
                    .collect(),
            ));
        }
        Ok(values)
    } else {
        if payload.to_string() != body {
            return Err(Error::Format);
        }
        match payload {
            Value::Array(parts) => Ok(parts),
            _ => Err(Error::Format),
        }
    }
}
