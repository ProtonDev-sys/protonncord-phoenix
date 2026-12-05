//! LZUTF8, the compression StegCloak (and so Vencord's InvisibleChat) uses:
//! UTF-8 bytes as they are, with repeats replaced by pointers back to an
//! earlier copy.
//!
//! A pointer is `110lllll 0ddddddd` for a distance under 128, or
//! `111lllll 0ddddddd dddddddd`, with a length of 4 to 31 bytes and a
//! distance of at most 32767. Valid UTF-8 never has a byte under 128 after
//! a lead byte (`11xxxxxx`), which is how the two are told apart.

/// The shortest and longest repeat made a pointer, and how far back one
/// may point.
const SHORTEST: usize = 4;
const LONGEST: usize = 31;
const FARTHEST: usize = 32767;
/// How many earlier places with the same four bytes are tried.
const TRIES: usize = 64;

/// `text` compressed.
pub fn compress(text: &str) -> Vec<u8> {
    let input = text.as_bytes();
    let mut out = Vec::with_capacity(input.len());
    // The last place each four bytes were seen, and the place before each.
    let mut last = std::collections::HashMap::<[u8; 4], usize>::new();
    let mut previous = vec![usize::MAX; input.len()];
    let mut at = 0;
    let mut seen = 0;
    while at < input.len() {
        // Every place before `at` is in the chains.
        while seen < at {
            if seen + SHORTEST <= input.len() {
                let key: [u8; 4] = input[seen..seen + 4].try_into().expect("four bytes");
                if let Some(before) = last.insert(key, seen) {
                    previous[seen] = before;
                }
            }
            seen += 1;
        }
        let mut best = (0, 0);
        if at + SHORTEST <= input.len() {
            let key: [u8; 4] = input[at..at + 4].try_into().expect("four bytes");
            let mut candidate = last.get(&key).copied();
            let mut tries = 0;
            while let Some(from) = candidate {
                let distance = at - from;
                if distance > FARTHEST || tries == TRIES {
                    break;
                }
                let length =
                    input[from..].iter().zip(&input[at..]).take(LONGEST).take_while(|(a, b)| a == b).count();
                // A long pointer costs a byte more, so it must win by more.
                let worth = if best.0 > 0 && best.1 < 128 && distance >= 128 { best.0 + best.0 / 2 } else { best.0 };
                if length >= SHORTEST && length > worth {
                    best = (length, distance);
                }
                candidate = (previous[from] != usize::MAX).then_some(previous[from]);
                tries += 1;
            }
        }
        let (length, distance) = best;
        if length >= SHORTEST {
            if distance < 128 {
                out.extend([0xc0 | length as u8, distance as u8]);
            } else {
                out.extend([0xe0 | length as u8, (distance >> 8) as u8, distance as u8]);
            }
            at += length;
        } else {
            out.push(input[at]);
            at += 1;
        }
    }
    out
}

/// What `compressed` stands for, or `None` if it is not LZUTF8 of UTF-8
/// text.
pub fn decompress(compressed: &[u8]) -> Option<String> {
    let mut out: Vec<u8> = Vec::with_capacity(compressed.len() * 2);
    let mut at = 0;
    while at < compressed.len() {
        let byte = compressed[at];
        let next = compressed.get(at + 1).copied();
        if byte >> 6 != 3 || next.is_none_or(|next| next >> 7 == 1) {
            out.push(byte);
            at += 1;
            continue;
        }
        let length = usize::from(byte & 31);
        let distance = if byte >> 5 == 6 {
            at += 2;
            usize::from(next?)
        } else {
            let low = *compressed.get(at + 2)?;
            at += 3;
            usize::from(next?) << 8 | usize::from(low)
        };
        let from = out.len().checked_sub(distance).filter(|_| distance > 0)?;
        for index in 0..length {
            out.push(out[from + index]);
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for text in [
            "",
            "a",
            "hello hello hello hello hello",
            "née, naïve café, née, naïve café, née, naïve café",
            "😀😀😀😀😀😀 mixed 😀😀😀😀 text",
            &"the quick brown fox jumps over the lazy dog. ".repeat(300),
        ] {
            assert_eq!(decompress(&compress(text)).as_deref(), Some(text), "{text}");
        }
        let long = "abcdefgh".repeat(40);
        assert!(compress(&long).len() < long.len() / 4);
    }

    #[test]
    fn reads_what_lzutf8_writes() {
        // lzutf8.compress("aaaaaaaaaa") as the JavaScript library makes it:
        // one literal, then a pointer of 9 bytes at distance 1.
        assert_eq!(decompress(&[b'a', 0xc9, 1]).as_deref(), Some("aaaaaaaaaa"));
        // A long pointer, and literal UTF-8 that looks like neither.
        let mut long = vec![b'x'; 200];
        long.extend_from_slice("é".as_bytes());
        long.extend([0xe4, 0, 200]);
        let text = decompress(&long).unwrap();
        assert_eq!(text.len(), 200 + 2 + 4);
        assert!(text.ends_with("xxxx"));
        assert_eq!(decompress(&[0xc5, 9]), None);
    }
}
