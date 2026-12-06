//! Phoenix's own fonts, for text on plugins' surfaces.
//!
//! Phoenix carries its fonts inside its image as whole TrueType files (the
//! `gg sans` family in its weights, `gg sans mono` and `ABC Ginto Discord
//! Nord`) and hands them to DirectWrite itself, so Windows does not have
//! them. The host finds each file by its table directory, checks that the
//! directory's tables lie inside the file, and reads the family from its
//! name table. Nothing of Phoenix's is changed.

use protoncord_hook::Image;
use std::sync::OnceLock;

/// The families taken.
const WANTED: [&str; 2] = ["gg sans", "ABC Ginto"];
/// The largest font file taken.
const LARGEST: usize = 8 << 20;

/// A font file found inside Phoenix.
pub(super) struct Face {
    pub(super) family: String,
    pub(super) bytes: Vec<u8>,
}

/// Phoenix's fonts, found the first time they are asked for.
pub(super) fn phoenix() -> &'static [Face] {
    static FACES: OnceLock<Vec<Face>> = OnceLock::new();
    FACES.get_or_init(|| {
        let started = std::time::Instant::now();
        let faces = match Image::main_module() {
            Ok(image) => find(&image),
            Err(_) => Vec::new(),
        };
        let mut families: Vec<&str> = faces.iter().map(|face| face.family.as_str()).collect();
        families.dedup();
        crate::log(
            "overlay",
            if faces.is_empty() { "WARN" } else { "INFO" },
            &format!(
                "found {} of Phoenix's fonts in {} ms ({})",
                faces.len(),
                started.elapsed().as_millis(),
                families.join(", ")
            ),
        );
        faces
    })
}

/// The first 12 bytes of a TrueType file with `tables` tables.
fn header(tables: u16) -> [u8; 12] {
    let power = 1u16 << (15 - tables.leading_zeros());
    let search = power * 16;
    let selector = power.trailing_zeros() as u16;
    let shift = tables * 16 - search;
    let [t0, t1] = tables.to_be_bytes();
    let [s0, s1] = search.to_be_bytes();
    let [e0, e1] = selector.to_be_bytes();
    let [r0, r1] = shift.to_be_bytes();
    [0, 1, 0, 0, t0, t1, s0, s1, e0, e1, r0, r1]
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// How long the font whose table directory starts `directory` is: where
/// its last table ends. `None` unless every table lies after the
/// directory, has a printable tag, and the font is not too large.
fn length(directory: &[u8]) -> Option<usize> {
    let tables = usize::from(u16_at(directory, 4)?);
    let start = 12 + tables * 16;
    let mut end = start;
    for record in 0..tables {
        let at = 12 + record * 16;
        let tag = directory.get(at..at + 4)?;
        if !tag.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ') {
            return None;
        }
        let offset = u32_at(directory, at + 8)? as usize;
        let size = u32_at(directory, at + 12)? as usize;
        if offset < start || size == 0 {
            return None;
        }
        end = end.max(offset.checked_add(size)?);
    }
    (end <= LARGEST).then_some(end)
}

/// A table of a whole font file.
fn table<'a>(font: &'a [u8], tag: &[u8; 4]) -> Option<&'a [u8]> {
    let tables = usize::from(u16_at(font, 4)?);
    (0..tables).find_map(|record| {
        let at = 12 + record * 16;
        (font.get(at..at + 4)? == tag).then_some(())?;
        let offset = u32_at(font, at + 8)? as usize;
        let size = u32_at(font, at + 12)? as usize;
        font.get(offset..offset.checked_add(size)?)
    })
}

/// The font's family from its name table: its typographic family (16)
/// where it has one, else its family (1), as Windows names it.
pub(super) fn family(font: &[u8]) -> Option<String> {
    let names = table(font, b"name")?;
    let count = usize::from(u16_at(names, 2)?);
    let strings = usize::from(u16_at(names, 4)?);
    let mut best: Option<(u8, String)> = None;
    for record in 0..count {
        let at = 6 + record * 12;
        let (platform, encoding, id) = (u16_at(names, at)?, u16_at(names, at + 2)?, u16_at(names, at + 6)?);
        if platform != 3 || encoding != 1 || !matches!(id, 1 | 16) {
            continue;
        }
        let size = usize::from(u16_at(names, at + 8)?);
        let offset = strings + usize::from(u16_at(names, at + 10)?);
        let Some(text) = names.get(offset..offset + size) else { continue };
        let units: Vec<u16> = text.chunks_exact(2).map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect();
        let Ok(name) = String::from_utf16(&units) else { continue };
        let rank = if id == 16 { 2 } else { 1 };
        if best.as_ref().is_none_or(|(best, _)| rank > *best) {
            best = Some((rank, name));
        }
    }
    best.map(|(_, name)| name)
}

/// Every font of the wanted families in the image's read-only data.
pub(super) fn find(image: &Image) -> Vec<Face> {
    let headers: Vec<[u8; 12]> = (4..=40).map(header).collect();
    let needles: Vec<&[u8]> = headers.iter().map(|header| &header[..]).collect();
    let mut faces = Vec::new();
    for (index, found) in image.find_data_all(&needles).into_iter().enumerate() {
        let tables = 4 + index;
        for at in found {
            let Some(directory) = image.read(at, 12 + 16 * tables) else { continue };
            let Some(length) = length(directory) else { continue };
            let Some(bytes) = image.read(at, length) else { continue };
            let Some(family) = family(bytes) else { continue };
            if WANTED.iter().any(|wanted| family.starts_with(wanted)) {
                faces.push(Face { family, bytes: bytes.to_vec() });
            }
        }
    }
    faces
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font of two tables: `head` and a name table naming `family`.
    fn font(family: &str) -> Vec<u8> {
        let name: Vec<u8> = family.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut names = Vec::new();
        names.extend_from_slice(&[0, 0, 0, 1, 0, 18]);
        // Windows, Unicode BMP, US English, family.
        names.extend_from_slice(&[0, 3, 0, 1, 4, 9, 0, 1]);
        names.extend_from_slice(&(name.len() as u16).to_be_bytes());
        names.extend_from_slice(&[0, 0]);
        names.extend_from_slice(&name);
        let mut bytes = header(2).to_vec();
        let start = 12 + 2 * 16;
        for (tag, offset, size) in [(b"head", start, 4), (b"name", start + 4, names.len())] {
            bytes.extend_from_slice(tag);
            bytes.extend_from_slice(&[0; 4]);
            bytes.extend_from_slice(&(offset as u32).to_be_bytes());
            bytes.extend_from_slice(&(size as u32).to_be_bytes());
        }
        bytes.extend_from_slice(b"head");
        bytes.extend_from_slice(&names);
        bytes
    }

    #[test]
    fn headers_are_truetypes() {
        assert_eq!(header(18), [0, 1, 0, 0, 0, 18, 1, 0, 0, 4, 0, 32]);
        assert_eq!(header(10), [0, 1, 0, 0, 0, 10, 0, 128, 0, 3, 0, 32]);
        assert_eq!(header(16), [0, 1, 0, 0, 0, 16, 1, 0, 0, 4, 0, 0]);
    }

    #[test]
    fn a_font_is_measured_and_named() {
        let bytes = font("gg sans");
        assert_eq!(length(&bytes), Some(bytes.len()));
        assert_eq!(family(&bytes).as_deref(), Some("gg sans"));
        // A table before the directory's end is not a font's.
        let mut broken = bytes.clone();
        broken[12 + 8..12 + 12].copy_from_slice(&4u32.to_be_bytes());
        assert_eq!(length(&broken), None);
        let mut tagged = bytes;
        tagged[12] = 0;
        assert_eq!(length(&tagged), None);
    }

    #[test]
    fn finds_phoenixs_fonts_in_the_installed_phoenix() {
        let Some(path) = std::env::var_os("LOCALAPPDATA")
            .map(|local| std::path::PathBuf::from(local).join(r"DiscordPhoenix\app\Discord.exe"))
            .filter(|path| path.is_file())
        else {
            return;
        };
        let image = Image::open(&path, None).unwrap();
        let faces = find(&image);
        let families: Vec<&str> = faces.iter().map(|face| face.family.as_str()).collect();
        assert!(families.iter().filter(|family| family.starts_with("gg sans")).count() >= 4, "{families:?}");
        assert!(families.contains(&"gg sans mono"), "{families:?}");
        eprintln!("fonts: {families:?}");
    }
}
