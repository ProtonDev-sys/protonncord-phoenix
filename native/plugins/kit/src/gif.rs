//! GIF reading, for plugins that draw a GIF on a surface
//! (`protoncord.overlay` takes PNG, JPEG or RGBA): each frame as it is
//! shown, whole and in RGBA, with its delay.

/// One frame of a GIF, the whole picture as it is shown then.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// `width * height` pixels, RGBA, not premultiplied.
    pub rgba: Vec<u8>,
    /// How long it is shown, in milliseconds.
    pub delay: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gif {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<Frame>,
}

/// The largest side read.
const MOST_SIDE: u32 = 4096;
/// The delay of a frame that names none, or a shorter one than browsers
/// show.
const DEFAULT_DELAY: u32 = 100;

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let taken = self.bytes.get(self.at..self.at.checked_add(count)?)?;
        self.at += count;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn short(&mut self) -> Option<u16> {
        let bytes = self.take(2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// The data sub-blocks that follow, joined.
    fn blocks(&mut self) -> Option<Vec<u8>> {
        let mut data = Vec::new();
        loop {
            let length = self.byte()? as usize;
            if length == 0 {
                return Some(data);
            }
            data.extend_from_slice(self.take(length)?);
        }
    }

    fn skip_blocks(&mut self) -> Option<()> {
        loop {
            let length = self.byte()? as usize;
            if length == 0 {
                return Some(());
            }
            self.take(length)?;
        }
    }
}

/// Reads at most `most_frames` frames of a GIF. `None` for what is not a
/// GIF this can read: too big, or broken before its first frame.
pub fn decode(bytes: &[u8], most_frames: usize) -> Option<Gif> {
    let mut reader = Reader { bytes, at: 0 };
    let signature = reader.take(6)?;
    if signature != b"GIF87a" && signature != b"GIF89a" {
        return None;
    }
    let width = u32::from(reader.short()?);
    let height = u32::from(reader.short()?);
    if width == 0 || height == 0 || width > MOST_SIDE || height > MOST_SIDE {
        return None;
    }
    let flags = reader.byte()?;
    let _background = reader.byte()?;
    let _aspect = reader.byte()?;
    let global = if flags & 0x80 != 0 { Some(reader.take(3 << ((flags & 7) + 1))?.to_vec()) } else { None };
    let pixels = (width * height) as usize;
    let mut canvas = vec![0u8; pixels * 4];
    let mut frames = Vec::new();
    // From the last Graphic Control Extension: disposal, delay and the
    // transparent index.
    let (mut disposal, mut delay, mut transparent) = (0u8, 0u32, None::<u8>);
    while frames.len() < most_frames {
        let Some(kind) = reader.byte() else { break };
        match kind {
            0x21 => {
                let label = reader.byte()?;
                if label == 0xF9 {
                    let data = reader.blocks()?;
                    if data.len() >= 4 {
                        disposal = (data[0] >> 2) & 7;
                        delay = u32::from(u16::from_le_bytes([data[1], data[2]])) * 10;
                        transparent = (data[0] & 1 != 0).then_some(data[3]);
                    }
                } else {
                    reader.skip_blocks()?;
                }
            }
            0x2C => {
                let left = u32::from(reader.short()?);
                let top = u32::from(reader.short()?);
                let frame_width = u32::from(reader.short()?);
                let frame_height = u32::from(reader.short()?);
                let frame_flags = reader.byte()?;
                let local = if frame_flags & 0x80 != 0 {
                    Some(reader.take(3 << ((frame_flags & 7) + 1))?.to_vec())
                } else {
                    None
                };
                let minimum = reader.byte()?;
                let data = reader.blocks()?;
                let Some(colours) = local.as_ref().or(global.as_ref()) else { break };
                let count = (frame_width * frame_height) as usize;
                let Some(mut indices) = lzw(&data, minimum, count) else { break };
                indices.resize(count, 0);
                if frame_flags & 0x40 != 0 {
                    indices = deinterlace(&indices, frame_width as usize, frame_height as usize);
                }
                let before = (disposal == 3).then(|| canvas.clone());
                for y in 0..frame_height {
                    let row = top + y;
                    if row >= height {
                        break;
                    }
                    for x in 0..frame_width {
                        let column = left + x;
                        if column >= width {
                            break;
                        }
                        let index = indices[(y * frame_width + x) as usize];
                        if Some(index) == transparent {
                            continue;
                        }
                        let at = index as usize * 3;
                        let Some(colour) = colours.get(at..at + 3) else { continue };
                        let pixel = ((row * width + column) * 4) as usize;
                        canvas[pixel..pixel + 4].copy_from_slice(&[colour[0], colour[1], colour[2], 255]);
                    }
                }
                let shown = if delay < 20 { DEFAULT_DELAY } else { delay };
                frames.push(Frame { rgba: canvas.clone(), delay: shown });
                match (disposal, before) {
                    (2, _) => {
                        for y in top..(top + frame_height).min(height) {
                            let start = ((y * width + left.min(width)) * 4) as usize;
                            let end = ((y * width + (left + frame_width).min(width)) * 4) as usize;
                            canvas[start..end].fill(0);
                        }
                    }
                    (3, Some(before)) => canvas = before,
                    _ => {}
                }
                (disposal, delay, transparent) = (0, 0, None);
            }
            _ => break,
        }
    }
    (!frames.is_empty()).then_some(Gif { width, height, frames })
}

/// A GIF's LZW image data as colour indices, at most `count` of them.
fn lzw(data: &[u8], minimum: u8, count: usize) -> Option<Vec<u8>> {
    if !(2..=8).contains(&minimum) {
        return None;
    }
    let clear = 1u16 << minimum;
    let end = clear + 1;
    // Each code's prefix code and last byte; codes below `clear` are the
    // indices themselves.
    let mut prefix = vec![0u16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut first = vec![0u8; 4096];
    for code in 0..clear {
        suffix[code as usize] = code as u8;
        first[code as usize] = code as u8;
    }
    let mut next = end + 1;
    let mut size = minimum + 1;
    let mut previous: Option<u16> = None;
    let mut out = Vec::with_capacity(count);
    let mut stack = Vec::with_capacity(4096);
    let (mut bits, mut held) = (0u32, 0u32);
    let mut bytes = data.iter();
    while out.len() < count {
        while held < u32::from(size) {
            let Some(&byte) = bytes.next() else { return Some(out) };
            bits |= u32::from(byte) << held;
            held += 8;
        }
        let code = (bits & ((1 << size) - 1)) as u16;
        bits >>= size;
        held -= u32::from(size);
        if code == clear {
            next = end + 1;
            size = minimum + 1;
            previous = None;
            continue;
        }
        if code == end {
            break;
        }
        let Some(last) = previous else {
            if code >= clear {
                return None;
            }
            out.push(code as u8);
            previous = Some(code);
            continue;
        };
        let known = code < next;
        if !known && code != next {
            return None;
        }
        // The string of `code`, or for the code about to be made, the
        // previous string and its own first byte.
        let mut walk = if known { code } else { last };
        if !known {
            stack.push(first[last as usize]);
        }
        while walk >= clear {
            stack.push(suffix[walk as usize]);
            walk = prefix[walk as usize];
        }
        stack.push(walk as u8);
        let head = walk as u8;
        while let Some(byte) = stack.pop() {
            out.push(byte);
        }
        if next < 4096 {
            prefix[next as usize] = last;
            suffix[next as usize] = head;
            first[next as usize] = first[last as usize];
            next += 1;
            if next == 1 << size && size < 12 {
                size += 1;
            }
        }
        previous = Some(code);
    }
    out.truncate(count);
    Some(out)
}

/// Rows of an interlaced image in their order: every 8th from 0, every 8th
/// from 4, every 4th from 2, then every 2nd from 1.
fn deinterlace(indices: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; indices.len()];
    let mut source = 0;
    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
        for row in (start..height).step_by(step) {
            out[row * width..(row + 1) * width].copy_from_slice(&indices[source * width..(source + 1) * width]);
            source += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2 by 2 GIF of four colours, one transparent, in two frames: the
    /// second draws one pixel over the first.
    fn two_frames() -> Vec<u8> {
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[2, 0, 2, 0, 0x81, 0, 0]);
        gif.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
        // Frame 1: delay 50 ms, index 3 transparent; pixels 0 1 2 3.
        gif.extend_from_slice(&[0x21, 0xF9, 4, 0x01, 5, 0, 3, 0]);
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0]);
        gif.extend_from_slice(&[2]);
        let codes = lzw_encode(&[0, 1, 2, 3], 2);
        gif.push(codes.len() as u8);
        gif.extend_from_slice(&codes);
        gif.push(0);
        // Frame 2: one pixel, index 2, at (1, 1).
        gif.extend_from_slice(&[0x21, 0xF9, 4, 0x00, 10, 0, 0, 0]);
        gif.extend_from_slice(&[0x2C, 1, 0, 1, 0, 1, 0, 1, 0, 0]);
        gif.extend_from_slice(&[2]);
        let codes = lzw_encode(&[2], 2);
        gif.push(codes.len() as u8);
        gif.extend_from_slice(&codes);
        gif.push(0);
        gif.push(0x3B);
        gif
    }

    /// A plain encoder for the tests: clear, one code a pixel (no strings
    /// learnt are used), end.
    fn lzw_encode(indices: &[u8], minimum: u8) -> Vec<u8> {
        let clear = 1u32 << minimum;
        let mut codes = vec![clear];
        codes.extend(indices.iter().map(|&index| u32::from(index)));
        codes.push(clear + 1);
        // Codes made grow the width as the decoder does.
        let (mut out, mut bits, mut held) = (Vec::new(), 0u32, 0u32);
        let mut size = u32::from(minimum) + 1;
        let mut next = clear + 2;
        for (at, code) in codes.iter().enumerate() {
            bits |= code << held;
            held += size;
            while held >= 8 {
                out.push(bits as u8);
                bits >>= 8;
                held -= 8;
            }
            // After the first pixel each code read makes one.
            if at >= 2 && at < codes.len() - 1 {
                next += 1;
                if next == 1 << size && size < 12 {
                    size += 1;
                }
            }
        }
        if held > 0 {
            out.push(bits as u8);
        }
        out
    }

    #[test]
    fn frames_are_drawn_over_each_other() {
        let gif = decode(&two_frames(), 10).unwrap();
        assert_eq!((gif.width, gif.height, gif.frames.len()), (2, 2, 2));
        let first = &gif.frames[0];
        assert_eq!(first.delay, 50);
        assert_eq!(&first.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&first.rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&first.rgba[8..12], &[0, 0, 255, 255]);
        assert_eq!(&first.rgba[12..16], &[0, 0, 0, 0], "index 3 is transparent");
        let second = &gif.frames[1];
        assert_eq!(second.delay, 100);
        assert_eq!(&second.rgba[12..16], &[0, 0, 255, 255]);
        assert_eq!(&second.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(decode(&two_frames(), 1).unwrap().frames.len(), 1);
    }

    #[test]
    fn strings_learnt_are_read_back() {
        // Codes for 0 0 0 0 0 0 with minimum 2: 4 (clear), 0, 6 (0 0),
        // 7 (0 0 0), 5 (end), in 3 bits each.
        let mut bits = 0u32;
        for (at, code) in [4u32, 0, 6, 7, 5].iter().enumerate() {
            bits |= code << (3 * at);
        }
        let data = bits.to_le_bytes();
        assert_eq!(lzw(&data[..2], 2, 6).unwrap(), [0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn what_is_not_a_gif_is_refused() {
        assert!(decode(b"PNG", 1).is_none());
        assert!(decode(b"GIF89a\x00\x00\x01\x00\x00\x00\x00", 1).is_none());
        let mut broken = two_frames();
        broken.truncate(30);
        assert!(decode(&broken, 1).is_none());
    }

    #[test]
    fn interlaced_rows_are_put_in_order() {
        let rows: Vec<u8> = (0..8).collect();
        // Stored as rows 0, 4, 2, 6, 1, 3, 5, 7.
        let stored = [0, 4, 2, 6, 1, 3, 5, 7];
        assert_eq!(deinterlace(&stored, 1, 8), rows);
    }
}
