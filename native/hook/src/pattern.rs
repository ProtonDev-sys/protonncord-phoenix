//! Byte patterns written as hex pairs, with `??` matching any byte.

use memchr::memmem;

/// A byte pattern such as `"48 8D 05 ?? ?? ?? ??"`. Constructing one in a
/// `const` validates it at compile time.
#[derive(Clone, Copy, Debug)]
pub struct Pattern(&'static str);

/// A parsed pattern: each byte, or `None` for a wildcard.
struct Parsed {
    bytes: Vec<Option<u8>>,
    /// Where the longest run of literal bytes starts, and a finder for it.
    anchor: (usize, memmem::Finder<'static>),
}

const fn hex(digit: u8) -> u8 {
    match digit {
        b'0'..=b'9' => digit - b'0',
        b'a'..=b'f' => digit - b'a' + 10,
        b'A'..=b'F' => digit - b'A' + 10,
        _ => panic!("pattern bytes are two hex digits or ??"),
    }
}

impl Pattern {
    /// Panics on malformed text, which fails compilation in a `const`.
    pub const fn new(text: &'static str) -> Self {
        let bytes = text.as_bytes();
        let mut index = 0;
        let mut count = 0;
        while index < bytes.len() {
            if bytes[index] == b' ' {
                index += 1;
                continue;
            }
            assert!(index + 1 < bytes.len(), "pattern ends inside a byte");
            if !(bytes[index] == b'?' && bytes[index + 1] == b'?') {
                hex(bytes[index]);
                hex(bytes[index + 1]);
            }
            assert!(
                index + 2 == bytes.len() || bytes[index + 2] == b' ',
                "pattern bytes are separated by spaces"
            );
            index += 2;
            count += 1;
        }
        assert!(count > 0, "pattern is empty");
        Self(text)
    }

    fn parse(self) -> Parsed {
        let bytes: Vec<Option<u8>> = self
            .0
            .split_ascii_whitespace()
            .map(|pair| {
                let pair = pair.as_bytes();
                (pair != b"??").then(|| hex(pair[0]) << 4 | hex(pair[1]))
            })
            .collect();
        let mut longest = (0, Vec::new());
        let mut start = 0;
        for end in 0..=bytes.len() {
            if end == bytes.len() || bytes[end].is_none() {
                if end - start > longest.1.len() {
                    longest = (start, bytes[start..end].iter().flatten().copied().collect());
                }
                start = end + 1;
            }
        }
        Parsed {
            bytes,
            anchor: (longest.0, memmem::Finder::new(&longest.1).into_owned()),
        }
    }

    /// The number of bytes the pattern spans.
    pub fn span(self) -> usize {
        self.0.split_ascii_whitespace().count()
    }

    /// Whether `bytes` starts with this pattern.
    pub fn matches(self, bytes: &[u8]) -> bool {
        let mut actual = bytes.iter();
        self.0.split_ascii_whitespace().all(|pair| {
            let pair = pair.as_bytes();
            actual
                .next()
                .is_some_and(|&byte| pair == b"??" || hex(pair[0]) << 4 | hex(pair[1]) == byte)
        })
    }

    /// The offset of every match in `haystack`.
    pub fn find_in(self, haystack: &[u8]) -> Vec<usize> {
        self.parse().find_in(haystack)
    }

    pub(crate) fn finder(self) -> impl Fn(&[u8]) -> Vec<usize> {
        let parsed = self.parse();
        move |haystack| parsed.find_in(haystack)
    }
}

impl Parsed {
    fn matches(&self, bytes: &[u8]) -> bool {
        bytes.len() >= self.bytes.len()
            && self
                .bytes
                .iter()
                .zip(bytes)
                .all(|(expected, actual)| expected.is_none_or(|expected| expected == *actual))
    }

    fn find_in(&self, haystack: &[u8]) -> Vec<usize> {
        let (offset, anchor) = &self.anchor;
        if anchor.needle().is_empty() {
            return (0..=haystack.len().saturating_sub(self.bytes.len()))
                .filter(|&at| self.matches(&haystack[at..]))
                .collect();
        }
        // Advance one byte past each anchor hit rather than past the whole
        // anchor, so an anchor that overlaps itself cannot hide a match.
        let mut found = Vec::new();
        let mut from = 0;
        while let Some(hit) = haystack.get(from..).and_then(|rest| anchor.find(rest)) {
            let at = from + hit;
            if let Some(start) = at.checked_sub(*offset)
                && self.matches(&haystack[start..])
            {
                found.push(start);
            }
            from = at + 1;
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::Pattern;

    #[test]
    fn finds_wildcard_matches() {
        const PATTERN: Pattern = Pattern::new("48 ?? 05 ?? 90");
        let haystack = [
            0x90, 0x48, 0x8d, 0x05, 0x11, 0x90, 0x48, 0x8b, 0x05, 0x22, 0x91,
        ];
        assert_eq!(PATTERN.find_in(&haystack), [1]);
        assert_eq!(PATTERN.span(), 5);
        assert!(PATTERN.matches(&haystack[1..]));
        assert!(!PATTERN.matches(&haystack[6..]));
    }

    #[test]
    fn anchors_on_a_literal_run_after_the_start() {
        const PATTERN: Pattern = Pattern::new("?? ?? AA BB CC");
        assert_eq!(
            PATTERN.find_in(&[1, 2, 0xaa, 0xbb, 0xcc, 0xaa, 0xbb, 0xcc]),
            [0, 3]
        );
    }

    #[test]
    fn finds_matches_of_a_self_overlapping_anchor() {
        const PATTERN: Pattern = Pattern::new("AA AA ?? BB");
        assert_eq!(PATTERN.find_in(&[0xaa, 0xaa, 0xaa, 0x00, 0xbb]), [1]);
    }

    #[test]
    fn all_wildcards_match_everywhere() {
        assert_eq!(Pattern::new("?? ??").find_in(&[1, 2, 3]), [0, 1]);
    }
}
