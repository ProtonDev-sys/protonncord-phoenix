//! Small helpers over `serde_json::Value`: Discord's answers are read as
//! they come and reshaped, never held in structs of their own.

use serde_json::{Map, Value};

/// Drops what is empty from an object, so answers stay short: missing
/// values, empty text, `false` and empty lists.
pub fn tidy(mut value: Value) -> Value {
    if let Value::Object(members) = &mut value {
        members.retain(|_, member| match member {
            Value::Null | Value::Bool(false) => false,
            Value::String(text) => !text.is_empty(),
            Value::Array(items) => !items.is_empty(),
            _ => true,
        });
    }
    value
}

/// The text in `value`, unless it is empty or not text.
pub fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

/// The items of `value`, none if it is not a list.
pub fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Each item of a list through `shape`; nothing if `value` is not a list.
pub fn each(value: &Value, shape: impl Fn(&Value) -> Value) -> Value {
    match value.as_array() {
        Some(items) => Value::Array(items.iter().map(shape).collect()),
        None => Value::Null,
    }
}

/// `value` unless it is zero, `false`, empty or missing.
pub fn nonzero(value: &Value) -> Value {
    let empty = match value {
        Value::Null => true,
        Value::Bool(set) => !set,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        _ => false,
    };
    if empty { Value::Null } else { value.clone() }
}

/// The members of `over` put into `under`, replacing those of the same
/// name. Either that is not an object counts as an empty one.
pub fn merged(under: Value, over: Value) -> Value {
    let mut members = match under {
        Value::Object(members) => members,
        _ => Map::new(),
    };
    if let Value::Object(over) = over {
        members.extend(over);
    }
    Value::Object(members)
}

/// A colour as Discord's number, written `#rrggbb`.
pub fn colour(number: u64) -> String {
    format!("#{number:06x}")
}

/// A colour written `#rrggbb`, or without the `#`, as Discord's number.
pub fn colour_number(text: &str) -> Option<u64> {
    u64::from_str_radix(text.trim().trim_start_matches('#'), 16).ok().filter(|number| *number <= 0xff_ffff)
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `bytes` in Base64, padded.
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = u32::from(chunk[0]) << 16 | u32::from(*chunk.get(1).unwrap_or(&0)) << 8 | u32::from(*chunk.get(2).unwrap_or(&0));
        for place in 0..4 {
            if place <= chunk.len() {
                out.push(BASE64[(word >> (18 - 6 * place) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The bytes `text` holds in Base64, padded or not. `None` for anything
/// else.
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut word, mut held) = (0u32, 0u8);
    for byte in text.bytes().filter(|byte| !byte.is_ascii_whitespace() && *byte != b'=') {
        let six = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        word = word << 6 | u32::from(six);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((word >> held) as u8);
        }
    }
    Some(out)
}

/// `text` as part of a path: what JavaScript's `encodeURIComponent` keeps
/// stays, every other byte is written `%XX`.
pub fn path_part(text: &str) -> String {
    escaped(text, b"-_.!~*'()", false)
}

/// `text` as a query's name or value, as a form writes it.
pub fn query_part(text: &str) -> String {
    escaped(text, b"*-._", true)
}

fn escaped(text: &str, kept: &[u8], plus: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || kept.contains(&byte) {
            out.push(byte as char);
        } else if plus && byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A query string from names and values, in order: a list is its name
/// once for each item, and what is missing or empty is left out.
pub fn query(values: &[(&str, Value)]) -> String {
    let mut parts = Vec::new();
    for (name, value) in values {
        let listed = match value {
            Value::Array(items) => items.as_slice(),
            one => std::slice::from_ref(one),
        };
        for one in listed {
            let written = match one {
                Value::Null => continue,
                Value::String(text) if text.is_empty() => continue,
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            parts.push(format!("{}={}", query_part(name), query_part(&written)));
        }
    }
    if parts.is_empty() { String::new() } else { format!("?{}", parts.join("&")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn what_is_empty_is_dropped_and_the_rest_kept() {
        let tidied = tidy(json!({"a": null, "b": "", "c": false, "d": [], "e": 0, "f": "x", "g": true, "h": [1], "i": {}}));
        assert_eq!(tidied, json!({"e": 0, "f": "x", "g": true, "h": [1], "i": {}}));
        assert_eq!(nonzero(&json!(0)), Value::Null);
        assert_eq!(nonzero(&json!(7)), json!(7));
        assert_eq!(merged(json!({"a": 1, "b": 2}), json!({"b": 3})), json!({"a": 1, "b": 3}));
    }

    #[test]
    fn base64_goes_both_ways() {
        for bytes in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar", &[0, 255, 254, 3]] {
            assert_eq!(from_base64(&base64(bytes)).as_deref(), Some(bytes));
        }
        assert_eq!(base64(&[1, 2, 3]), "AQID");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(from_base64("Zm8"), Some(b"fo".to_vec()));
        assert_eq!(from_base64("Zm 8=\n"), Some(b"fo".to_vec()));
        assert_eq!(from_base64("Zm$8"), None);
    }

    #[test]
    fn paths_and_queries_are_escaped_as_discord_takes_them() {
        assert_eq!(path_part("\u{1F44D}"), "%F0%9F%91%8D");
        assert_eq!(path_part("party:123"), "party%3A123");
        assert_eq!(path_part("a b/c"), "a%20b%2Fc");
        let written = query(&[
            ("limit", json!(5)),
            ("author_id", json!(["7", "8"])),
            ("content", json!("a b&c")),
            ("pinned", json!(true)),
            ("none", Value::Null),
            ("empty", json!("")),
        ]);
        assert_eq!(written, "?limit=5&author_id=7&author_id=8&content=a+b%26c&pinned=true");
        assert_eq!(query(&[("none", Value::Null)]), "");
    }

    #[test]
    fn colours_are_read_and_written() {
        assert_eq!(colour(0xff0000), "#ff0000");
        assert_eq!(colour(0xff), "#0000ff");
        assert_eq!(colour_number("#00ff00"), Some(0x00ff00));
        assert_eq!(colour_number("00FF00"), Some(0x00ff00));
        assert_eq!(colour_number("green"), None);
        assert_eq!(colour_number("#1234567"), None);
    }
}
