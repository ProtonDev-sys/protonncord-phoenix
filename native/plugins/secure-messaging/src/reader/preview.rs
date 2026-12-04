//! Which revealed, authenticated attachments are pictures the reader can
//! show. The host draws them; only a plain, bounded PNG or JPEG is handed
//! over, with everything but the picture itself taken out first.
use super::OpenFile;
use zeroize::Zeroizing;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 4 * 1024 * 1024;
const MAX_SEGMENTS: usize = 4096;

pub(super) struct Image {
    pub width: u32,
    pub height: u32,
    /// The picture as a PNG or JPEG with nothing else in it.
    pub bytes: Zeroizing<Vec<u8>>,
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

pub(super) fn picture(file: &OpenFile) -> Option<Image> {
    if file.data.len() > MAX_BYTES {
        return None;
    }
    let mime = file.mime.split(';').next()?.trim();
    let (width, height, bytes) = if mime.eq_ignore_ascii_case("image/png") {
        png(&file.data)?
    } else if mime.eq_ignore_ascii_case("image/jpeg") {
        jpeg(&file.data)?
    } else {
        return None;
    };
    Some(Image { width, height, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    // A 2x1 RGBA PNG with one opaque red pixel and one transparent blue pixel.
    const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 244, 34, 127, 138, 0, 0, 0, 20, 73, 68, 65, 84, 120, 1, 1, 9, 0, 246, 255, 0, 255,
        0, 0, 255, 0, 0, 255, 0, 14, 250, 2, 254, 86, 162, 14, 26, 0, 0, 0, 0, 73, 69, 78, 68, 174,
        66, 96, 130,
    ];

    fn gray_jpeg() -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
        bytes.extend([1; 64]); // unit quantization table
        bytes.extend([0xff, 0xc0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        for table in [0, 0x10] {
            // one zero coefficient and end-of-block
            bytes.extend([0xff, 0xc4, 0, 20, table, 1]);
            bytes.extend([0; 16]);
        }
        bytes.extend([0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0, 0x3f, 0xff, 0xd9]);
        bytes
    }

    fn file(mime: &str, data: &[u8]) -> OpenFile {
        OpenFile {
            name: "synthetic.fixture".into(),
            mime: mime.into(),
            data: Zeroizing::new(data.to_vec()),
            spoiler: false,
            width: None,
            height: None,
            duration: None,
            waveform: None,
            description: None,
        }
    }

    #[test]
    fn bounded_png_and_jpeg_are_pictures_without_their_metadata() {
        let image = picture(&file("image/png", PNG)).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(&**image.bytes, PNG);
        let mut noted = PNG.to_vec();
        let mut text = vec![0, 0, 0, 4];
        text.extend_from_slice(&[b't', b'E', b'X', b't', b'k', 0, b'v', b'v']);
        text.extend(png_crc(&text[4..]).to_be_bytes());
        noted.splice(33..33, text);
        assert_eq!(&**picture(&file("image/png", &noted)).unwrap().bytes, PNG);
        let jpeg = picture(&file("IMAGE/JPEG", &gray_jpeg())).unwrap();
        assert_eq!((jpeg.width, jpeg.height), (1, 1));
        assert_eq!(&**jpeg.bytes, gray_jpeg().as_slice());
    }

    #[test]
    fn unsupported_malformed_and_oversized_images_fall_back() {
        for (mime, bytes) in [
            ("text/plain", PNG),
            ("image/svg+xml", b"<svg/>"),
            ("image/jpeg", PNG),
            ("image/png", &PNG[..PNG.len() - 1]),
            ("image/png", b"not a picture"),
        ] {
            assert!(picture(&file(mime, bytes)).is_none());
        }
        let mut corrupt = PNG.to_vec();
        corrupt[41..61].fill(0); // IDAT cannot inflate
        assert!(picture(&file("image/png", &corrupt)).is_none());
        let mut large = PNG.to_vec();
        for (w, h) in [(0u32, 1u32), (4097, 1), (4096, 4096), (u32::MAX, u32::MAX)] {
            large[16..20].copy_from_slice(&w.to_be_bytes());
            large[20..24].copy_from_slice(&h.to_be_bytes());
            let checksum = png_crc(&large[12..29]);
            large[29..33].copy_from_slice(&checksum.to_be_bytes());
            assert!(png(&large).is_none());
        }
        let mut oversized = file("image/png", PNG);
        oversized.data.resize(MAX_BYTES + 1, 0);
        assert!(picture(&oversized).is_none());
        let mut animated = PNG.to_vec();
        let mut animation = b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0".to_vec();
        animation.extend(png_crc(&animation[4..]).to_be_bytes());
        animated.splice(33..33, animation);
        assert!(png(&animated).is_none());
        let mut second_frame = gray_jpeg();
        second_frame.splice(second_frame.len() - 2..second_frame.len() - 2, [0xff, 0xc0]);
        assert!(jpeg(&second_frame).is_none());
    }
}
