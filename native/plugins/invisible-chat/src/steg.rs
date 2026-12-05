//! StegCloak, as Vencord's InvisibleChat uses it (`new StegCloak(true,
//! false)`): a secret, compressed and encrypted with a password, written as
//! zero-width characters before a word of a cover text.
//!
//! Hiding: LZUTF8-compress the secret and invert every byte; derive 48
//! bytes from the password and 8 random salt bytes with PBKDF2-SHA512
//! (10000 rounds), the first 16 the counter and the rest the key of
//! AES-256-CTR; encrypt, and put the salt first. Each two bits become one
//! of four zero-width characters, after a fifth that says "encrypted, no
//! integrity check". Then the two characters whose pairs repeat most are
//! found, each pair of them replaced with one of two more characters, and a
//! character naming the two goes first. The stream goes in front of a word
//! of the cover text, in its first half.

use aes::Aes256;
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use protonncord_plugin_kit::lzutf8;
use sha2::Sha512;

/// StegCloak's characters: U+200C, U+200D, U+2061, U+2062, U+2063, U+2064.
pub const ZWC: [char; 6] = ['\u{200c}', '\u{200d}', '\u{2061}', '\u{2062}', '\u{2063}', '\u{2064}'];
/// What InvisibleChat ends a secret with, so a wrong password shows.
pub const MARK: char = '\u{200b}';
const SALT: usize = 8;
const ROUNDS: u32 = 10_000;

fn is_zwc(c: char) -> bool {
    ZWC.contains(&c)
}

/// PBKDF2 with HMAC-SHA512, 48 bytes.
fn derive(password: &str, salt: &[u8]) -> [u8; 48] {
    let mut out = [0u8; 48];
    let keyed = Hmac::<Sha512>::new_from_slice(password.as_bytes()).expect("any key length");
    for (block, chunk) in out.chunks_mut(64).enumerate() {
        let mut mac = keyed.clone();
        mac.update(salt);
        mac.update(&(block as u32 + 1).to_be_bytes());
        let mut u = mac.finalize().into_bytes();
        let mut t = u;
        for _ in 1..ROUNDS {
            let mut mac = keyed.clone();
            mac.update(&u);
            u = mac.finalize().into_bytes();
            t.iter_mut().zip(u.iter()).for_each(|(t, u)| *t ^= u);
        }
        chunk.copy_from_slice(&t[..chunk.len()]);
    }
    out
}

/// AES-256-CTR with the counter and key from the password and salt; the
/// same both ways.
fn crypt(password: &str, salt: &[u8], data: &mut [u8]) {
    let derived = derive(password, salt);
    let mut cipher = ctr::Ctr128BE::<Aes256>::new((&derived[16..]).into(), (&derived[..16]).into());
    cipher.apply_keystream(data);
}

/// The pairs table: the character naming two repeat characters.
const PAIRS: [(usize, usize); 6] = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];

/// The two of the first four characters whose doubled runs save the most,
/// as StegCloak's `findOptimal` ranks them, in order.
fn repeat_pair(stream: &[char]) -> (usize, usize) {
    // For each character, the score of each run length 2 and up.
    let mut scores: [std::collections::BTreeMap<usize, usize>; 4] = Default::default();
    let mut j = 0;
    while j < stream.len() {
        let mut count = 1;
        while j + 1 < stream.len() && stream[j] == stream[j + 1] {
            count += 1;
            j += 1;
        }
        if count >= 2
            && let Some(which) = ZWC[..4].iter().position(|&c| c == stream[j])
        {
            for length in 2..=count {
                *scores[which].entry(length).or_default() += count / length * (length - 1);
            }
        }
        j += 1;
    }
    // Ranked by score, ties in the order of the characters and then of the
    // lengths as JavaScript lists them (numbers as text sort by value).
    let mut ranked: Vec<(usize, usize, usize)> = Vec::new();
    for (which, lengths) in scores.iter().enumerate() {
        for (&length, &score) in lengths {
            ranked.push((which, length, score));
        }
    }
    ranked.sort_by(|a, b| b.2.cmp(&a.2));
    let mut chosen: Vec<usize> = Vec::new();
    // StegCloak takes the entries whose length starts with the digit 2.
    for (which, length, _) in ranked {
        if chosen.len() == 2 {
            break;
        }
        if length.to_string().starts_with('2') && !chosen.contains(&which) {
            chosen.push(which);
        }
    }
    for which in 0..4 {
        if chosen.len() < 2 && !chosen.contains(&which) {
            chosen.push(which);
        }
    }
    chosen.sort_unstable();
    (chosen[0], chosen[1])
}

/// Replaces every `from` with `to`, left to right, as a global regular
/// expression does.
fn replace(stream: &[char], from: &[char], to: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(stream.len());
    let mut at = 0;
    while at < stream.len() {
        if stream[at..].starts_with(from) {
            out.extend_from_slice(to);
            at += from.len();
        } else {
            out.push(stream[at]);
            at += 1;
        }
    }
    out
}

/// The zero-width stream for `secret` under `password`, with the salt
/// given.
fn stream(secret: &str, password: &str, salt: [u8; SALT]) -> String {
    let mut data: Vec<u8> = lzutf8::compress(secret).into_iter().map(|byte| !byte).collect();
    crypt(password, &salt, &mut data);
    let payload: Vec<u8> = salt.into_iter().chain(data).collect();
    let mut chars = vec![ZWC[1]];
    for byte in payload {
        for shift in [6, 4, 2, 0] {
            chars.push(ZWC[usize::from(byte >> shift & 3)]);
        }
    }
    let (a, b) = repeat_pair(&chars);
    let flag = PAIRS.iter().position(|&pair| pair == (a, b)).expect("a pair of the first four");
    // StegCloak replaces the second pair first.
    let chars = replace(&chars, &[ZWC[b], ZWC[b]], &[ZWC[5]]);
    let chars = replace(&chars, &[ZWC[a], ZWC[a]], &[ZWC[4]]);
    std::iter::once(ZWC[flag]).chain(chars).collect()
}

/// `secret` hidden in `cover` under `password`; `None` when the cover has
/// fewer than two words. `pick` chooses the word, as StegCloak does at
/// random, from how many it may be.
pub fn hide(secret: &str, password: &str, cover: &str, salt: [u8; SALT], pick: impl FnOnce(usize) -> usize) -> Option<String> {
    let words: Vec<&str> = cover.split(' ').collect();
    if words.len() < 2 {
        return None;
    }
    let target = pick(words.len() / 2).min(words.len() / 2 - 1) + 1;
    let hidden = stream(secret, password, salt);
    let mut out: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
    out[target] = format!("{hidden}{}", words[target]);
    Some(out.join(" "))
}

/// Whether `text` holds a hidden stream.
pub fn holds_secret(text: &str) -> bool {
    text.split(' ').any(|word| word.chars().take_while(|&c| is_zwc(c)).count() >= 8)
}

/// The secret hidden in `text`, opened with `password`, or `None` if there
/// is none or the password does not open it. The mark InvisibleChat adds
/// is kept.
pub fn reveal(text: &str, password: &str) -> Option<String> {
    // StegCloak uses the last word that has zero-width characters.
    let word = text.split(' ').filter(|word| word.chars().any(is_zwc)).last()?;
    let stream: Vec<char> = word.chars().take_while(|&c| is_zwc(c)).collect();
    let (&flag, rest) = stream.split_first()?;
    let (a, b) = *PAIRS.get(ZWC.iter().position(|&c| c == flag)?)?;
    let rest = replace(rest, &[ZWC[5]], &[ZWC[b], ZWC[b]]);
    let rest = replace(&rest, &[ZWC[4]], &[ZWC[a], ZWC[a]]);
    // Encrypted without an integrity check.
    let (&kind, bits) = rest.split_first()?;
    if kind != ZWC[1] || bits.len() % 4 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(bits.len() / 4);
    for four in bits.chunks(4) {
        let mut byte = 0u8;
        for &c in four {
            byte = byte << 2 | ZWC[..4].iter().position(|&z| z == c)? as u8;
        }
        bytes.push(byte);
    }
    if bytes.len() < SALT {
        return None;
    }
    let (salt, data) = bytes.split_at_mut(SALT);
    crypt(password, salt, data);
    let inverted: Vec<u8> = data.iter().map(|byte| !byte).collect();
    lzutf8::decompress(&inverted)
}

/// The secret in `text` opened with the first of `passwords` that opens
/// it, without its mark.
pub fn open<'a>(text: &str, passwords: impl IntoIterator<Item = &'a str>) -> Option<String> {
    passwords.into_iter().find_map(|password| {
        let secret = reveal(text, password)?;
        secret.strip_suffix(MARK).map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for (secret, cover) in [
            ("meet at nine", "nothing to see here"),
            ("ünïcödé 😀 and a longer secret, with repeats repeats repeats", "two words"),
            ("", "a b c d e f"),
        ] {
            for pick in [0, 1, 7] {
                let hidden = hide(&format!("{secret}{MARK}"), "password", cover, [7, 1, 2, 3, 4, 5, 6, 9], |_| pick).unwrap();
                assert_eq!(hidden.chars().filter(|&c| !is_zwc(c)).collect::<String>(), cover);
                assert!(holds_secret(&hidden));
                assert_eq!(open(&hidden, ["wrong", "password"]).as_deref(), Some(secret), "{hidden:?}");
                assert_eq!(open(&hidden, ["Password"]), None);
            }
        }
        assert_eq!(hide("x", "p", "oneword", [0; 8], |_| 0), None);
        assert!(!holds_secret("plain text"));
    }

    #[test]
    fn opens_what_stegcloak_hid() {
        // `new StegCloak(true, false).hide("hi there​", "password",
        // "nothing to see here")`, from the library Vencord loads.
        let stream: String = "\u{2062}\u{2063}\u{200d}\u{2061}\u{200d}\u{2061}\u{200d}\u{2061}\u{200d}\u{2064}\u{200c}\u{2061}\u{2063}\u{200c}\u{2062}\u{200d}\u{200c}\u{2062}\u{2062}\u{200c}\u{2061}\u{2062}\u{200c}\u{2064}\u{2061}\u{200c}\u{200d}\u{2064}\u{2062}\u{2061}\u{200d}\u{200c}\u{200c}\u{2061}\u{2063}\u{200c}\u{2061}\u{2062}\u{2061}\u{200c}\u{2063}\u{200d}\u{200c}\u{2062}\u{2062}\u{200d}\u{200c}\u{200c}\u{2062}\u{200c}\u{2064}\u{200c}\u{200d}\u{200c}\u{2063}\u{200d}\u{200c}\u{200c}\u{200d}\u{2064}\u{2062}\u{2062}\u{2061}\u{200d}\u{2061}\u{2062}\u{2062}\u{200c}".into();
        let hidden = format!("nothing to {stream}see here");
        assert_eq!(open(&hidden, ["password"]).as_deref(), Some("hi there"));
        assert_eq!(open(&hidden, ["Password"]), None);
    }
}
