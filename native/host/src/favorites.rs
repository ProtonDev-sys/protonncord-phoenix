//! The account's favourite GIFs, emojis and stickers, and a server's own
//! emojis and stickers, for `protoncord.expressions`.
//!
//! Discord keeps favourites in the account's second settings blob,
//! `GET /users/@me/settings-proto/2` (`FrecencyUserSettings`): a base64
//! protobuf whose field 2 holds the favourite GIFs (a map from the GIF's
//! link to its format, `src`, width, height and order), field 3 the
//! favourite stickers' IDs and field 5 the favourite emojis (a standard
//! emoji's name, or a server emoji's ID). The host reads it with Phoenix's
//! own session, as Phoenix does, and keeps it for a short while. Nothing
//! is written.

use serde_json::{Value, json};
use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// How long a read of the settings is used before it is read again.
const FRESH: Duration = Duration::from_secs(30);

/// What the account has as favourites.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Favorites {
    pub(crate) gifs: Vec<Gif>,
    pub(crate) emojis: Vec<String>,
    pub(crate) stickers: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Gif {
    /// The link the GIF is sent as.
    pub(crate) url: String,
    /// Where its picture is.
    pub(crate) src: String,
    /// 1 an image, 2 a video.
    pub(crate) format: u64,
    pub(crate) width: u64,
    pub(crate) height: u64,
    /// Larger for a later favourite.
    pub(crate) order: u64,
}

static READ: Mutex<Option<(Instant, Favorites)>> = Mutex::new(None);

/// The account's favourites, from a read at most [`FRESH`] old.
pub(crate) fn read() -> Result<Favorites, String> {
    if let Some((at, favorites)) = READ.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
        && at.elapsed() < FRESH
    {
        return Ok(favorites.clone());
    }
    let body = crate::session::json("GET", "/users/@me/settings-proto/2", None)?;
    let answer: Value = serde_json::from_slice(&body).map_err(|_| "the settings answer is not JSON")?;
    let blob = answer["settings"].as_str().ok_or("the settings answer has no settings")?;
    let favorites = parse(&base64(blob).ok_or("the settings are not base64")?).ok_or("the settings do not read as protobuf")?;
    *READ.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), favorites.clone()));
    Ok(favorites)
}

/// Reads the favourites again on a thread of the host's own when the last
/// read is older than [`FRESH`]; never waits for it. For Phoenix's thread.
pub(crate) fn refresh() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static READING: AtomicBool = AtomicBool::new(false);
    static TRIED: Mutex<Option<Instant>> = Mutex::new(None);
    let fresh = READ.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|(at, _)| at.elapsed() < FRESH);
    {
        // A read that failed is not tried again at once.
        let mut tried = TRIED.lock().unwrap_or_else(PoisonError::into_inner);
        if fresh || tried.is_some_and(|at| at.elapsed() < FRESH) || READING.swap(true, Ordering::AcqRel) {
            return;
        }
        *tried = Some(Instant::now());
    }
    let started = std::thread::Builder::new().name("protoncord-favorites".into()).spawn(|| {
        // Before Phoenix has signed in there is no session to read with:
        // tried again for a minute.
        let mut got = read();
        for _ in 0..12 {
            if !matches!(&got, Err(why) if why == crate::send::SESSION_UNAVAILABLE) {
                break;
            }
            std::thread::sleep(Duration::from_secs(5));
            got = read();
        }
        match got {
            Ok(favorites) => crate::log(
                "expressions",
                "INFO",
                &format!("read the account's favourites: {} GIFs, {} emojis, {} stickers", favorites.gifs.len(), favorites.emojis.len(), favorites.stickers.len()),
            ),
            Err(why) => crate::log("expressions", "WARN", &format!("the account's favourites could not be read: {why}")),
        }
        READING.store(false, Ordering::Release);
    });
    if started.is_err() {
        READING.store(false, Ordering::Release);
    }
}

/// The last favourites read, however old, without reading again.
pub(crate) fn cached() -> Option<Favorites> {
    READ.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(_, favorites)| favorites.clone())
}

/// Favourite GIFs as JSON, the latest first.
pub(crate) fn gifs_json(favorites: &Favorites) -> String {
    let gifs: Vec<Value> = favorites
        .gifs
        .iter()
        .map(|gif| json!({"url": gif.url, "src": gif.src, "format": gif.format, "width": gif.width, "height": gif.height}))
        .collect();
    Value::Array(gifs).to_string()
}

/// Favourite emojis as JSON, in the account's order.
pub(crate) fn emojis_json(favorites: &Favorites) -> String {
    json!(favorites.emojis).to_string()
}

/// Favourite stickers' IDs as JSON strings.
pub(crate) fn stickers_json(favorites: &Favorites) -> String {
    Value::Array(favorites.stickers.iter().map(|id| Value::String(id.to_string())).collect()).to_string()
}

/// A server's own emojis and stickers, as Discord lists them to members:
/// `{"emojis": [{"id", "name", "animated"}], "stickers": [{"id", "name",
/// "format_type"}]}`.
pub(crate) fn server(guild: u64) -> Result<String, String> {
    let get = |path: String| -> Result<Value, String> {
        let body = crate::session::json("GET", &path, None)?;
        serde_json::from_slice(&body).map_err(|_| format!("{path} did not answer JSON"))
    };
    let emojis = get(format!("/guilds/{guild}/emojis"))?;
    let stickers = get(format!("/guilds/{guild}/stickers"))?;
    let emojis: Vec<Value> = emojis
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|emoji| {
            Some(json!({"id": emoji["id"].as_str()?, "name": emoji["name"].as_str()?, "animated": emoji["animated"].as_bool().unwrap_or(false)}))
        })
        .collect();
    let stickers: Vec<Value> = stickers
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sticker| {
            Some(json!({"id": sticker["id"].as_str()?, "name": sticker["name"].as_str()?, "format_type": sticker["format_type"].as_u64().unwrap_or(1)}))
        })
        .collect();
    Ok(json!({"emojis": emojis, "stickers": stickers}).to_string())
}

/// Standard base64, with or without padding.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0u32);
    for byte in text.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

/// One protobuf field: its number and its value.
enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64(u64),
    Fixed32,
}

/// The fields of a protobuf message, or `None` when it does not read as one.
fn fields(mut bytes: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
    fn varint(bytes: &mut &[u8]) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = bytes.split_first()?;
            *bytes = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let key = varint(&mut bytes)?;
        let field = match key & 7 {
            0 => Field::Varint(varint(&mut bytes)?),
            1 => {
                let (value, rest) = bytes.split_first_chunk::<8>()?;
                bytes = rest;
                Field::Fixed64(u64::from_le_bytes(*value))
            }
            2 => {
                let length = usize::try_from(varint(&mut bytes)?).ok()?;
                let (value, rest) = (bytes.get(..length)?, bytes.get(length..)?);
                bytes = rest;
                Field::Bytes(value)
            }
            5 => {
                bytes = bytes.get(4..)?;
                Field::Fixed32
            }
            _ => return None,
        };
        out.push((key >> 3, field));
    }
    Some(out)
}

fn text(field: &Field<'_>) -> Option<String> {
    match field {
        Field::Bytes(bytes) => std::str::from_utf8(bytes).ok().map(str::to_owned),
        _ => None,
    }
}

/// Reads `FrecencyUserSettings`' favourites.
fn parse(blob: &[u8]) -> Option<Favorites> {
    let mut favorites = Favorites::default();
    for (number, field) in fields(blob)? {
        let Field::Bytes(inner) = field else { continue };
        match number {
            // FavoriteGIFs { map<string, FavoriteGIF> gifs = 1; ... }
            2 => {
                for (number, entry) in fields(inner)? {
                    let (1, Field::Bytes(entry)) = (number, entry) else { continue };
                    let mut gif = Gif::default();
                    for (number, part) in fields(entry)? {
                        match (number, &part) {
                            (1, _) => gif.url = text(&part)?,
                            (2, Field::Bytes(value)) => {
                                for (number, part) in fields(value)? {
                                    match (number, &part) {
                                        (1, Field::Varint(value)) => gif.format = *value,
                                        (2, _) => gif.src = text(&part)?,
                                        (3, Field::Varint(value)) => gif.width = *value,
                                        (4, Field::Varint(value)) => gif.height = *value,
                                        (5, Field::Varint(value)) => gif.order = *value,
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if !gif.url.is_empty() {
                        favorites.gifs.push(gif);
                    }
                }
            }
            // FavoriteStickers { repeated fixed64 sticker_ids = 1; }
            3 => {
                for (number, part) in fields(inner)? {
                    match (number, part) {
                        (1, Field::Fixed64(id)) => favorites.stickers.push(id),
                        (1, Field::Bytes(packed)) => {
                            favorites.stickers.extend(packed.chunks_exact(8).map(|id| u64::from_le_bytes(id.try_into().unwrap())));
                        }
                        _ => {}
                    }
                }
            }
            // FavoriteEmojis { repeated string emojis = 1; }
            5 => {
                for (number, part) in fields(inner)? {
                    if number == 1 {
                        favorites.emojis.push(text(&part)?);
                    }
                }
            }
            _ => {}
        }
    }
    favorites.gifs.sort_by(|a, b| b.order.cmp(&a.order));
    Some(favorites)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut value: u64, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn bytes(number: u64, value: &[u8], out: &mut Vec<u8>) {
        varint(number << 3 | 2, out);
        varint(value.len() as u64, out);
        out.extend_from_slice(value);
    }

    fn number(number: u64, value: u64, out: &mut Vec<u8>) {
        varint(number << 3, out);
        varint(value, out);
    }

    fn gif(url: &str, src: &str, order: u64) -> Vec<u8> {
        let mut value = Vec::new();
        number(1, 1, &mut value);
        bytes(2, src.as_bytes(), &mut value);
        number(3, 498, &mut value);
        number(4, 280, &mut value);
        number(5, order, &mut value);
        let mut entry = Vec::new();
        bytes(1, url.as_bytes(), &mut entry);
        bytes(2, &value, &mut entry);
        let mut map = Vec::new();
        bytes(1, &entry, &mut map);
        map
    }

    #[test]
    fn reads_favourites_from_the_settings() {
        let mut gifs = gif("https://tenor.com/view/a", "https://media.tenor.com/a.gif", 1);
        gifs.extend(gif("https://klipy.com/gifs/b", "https://static.klipy.com/b.gif", 2));
        number(2, 1, &mut gifs);
        let mut stickers = Vec::new();
        varint(1 << 3 | 1, &mut stickers);
        stickers.extend_from_slice(&781291131828699156u64.to_le_bytes());
        let mut emojis = Vec::new();
        bytes(1, b"skull", &mut emojis);
        bytes(1, b"1159424761869369354", &mut emojis);
        let mut blob = Vec::new();
        bytes(1, &[8, 1], &mut blob);
        bytes(2, &gifs, &mut blob);
        bytes(3, &stickers, &mut blob);
        bytes(5, &emojis, &mut blob);
        bytes(6, &[10, 0], &mut blob);
        let favorites = parse(&blob).unwrap();
        assert_eq!(favorites.gifs.iter().map(|gif| gif.url.as_str()).collect::<Vec<_>>(), ["https://klipy.com/gifs/b", "https://tenor.com/view/a"]);
        assert_eq!(favorites.gifs[0].src, "https://static.klipy.com/b.gif");
        assert_eq!((favorites.gifs[0].width, favorites.gifs[0].height, favorites.gifs[0].format), (498, 280, 1));
        assert_eq!(favorites.stickers, [781291131828699156]);
        assert_eq!(favorites.emojis, ["skull", "1159424761869369354"]);
        assert_eq!(emojis_json(&favorites), r#"["skull","1159424761869369354"]"#);
        assert_eq!(stickers_json(&favorites), r#"["781291131828699156"]"#);
        let listed: Value = serde_json::from_str(&gifs_json(&favorites)).unwrap();
        assert_eq!(listed[0], json!({"url": "https://klipy.com/gifs/b", "src": "https://static.klipy.com/b.gif", "format": 1, "width": 498, "height": 280}));
    }

    #[test]
    fn refuses_what_is_not_protobuf() {
        assert_eq!(parse(&[0x12, 0x05, 1]), None);
        assert_eq!(parse(&[]), Some(Favorites::default()));
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64("+/8=").unwrap(), [0xfb, 0xff]);
        assert_eq!(base64("a*b"), None);
    }
}
