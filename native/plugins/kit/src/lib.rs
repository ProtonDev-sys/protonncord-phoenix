//! What the bundled plugins share: changing the JSON body of a message on
//! its way out, and a plugin's composer button.

pub use serde_json;
pub mod render;
use serde_json::{Map, Value};

/// The `content` of a message body, if it has text.
pub fn content(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value.get("content")?.as_str().map(str::to_owned)
}

/// A message body with its `content` replaced by what `change` makes of it,
/// or `None` when `change` leaves it or the body has no text.
pub fn edit_content(body: &str, change: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    edit_body(body, |fields| {
        let Some(Value::String(content)) = fields.get("content") else { return false };
        if content.is_empty() {
            return false;
        }
        match change(content) {
            Some(new) if new != *content => {
                fields.insert("content".to_owned(), Value::String(new));
                true
            }
            _ => false,
        }
    })
}

/// A message body as `change` leaves its fields, or `None` when `change`
/// says it changed nothing.
pub fn edit_body(body: &str, change: impl FnOnce(&mut Map<String, Value>) -> bool) -> Option<String> {
    let Value::Object(mut fields) = serde_json::from_str(body).ok()? else { return None };
    change(&mut fields).then(|| Value::Object(fields).to_string())
}

/// When a Discord ID (a snowflake) was made, in milliseconds since 1970.
pub fn snowflake_millis(id: u64) -> u64 {
    (id >> 22) + 1_420_070_400_000
}

/// The message a menu item was clicked on, from the click's target.
pub fn clicked_message(target: &str) -> Option<Map<String, Value>> {
    let Value::Object(mut target) = serde_json::from_str(target).ok()? else { return None };
    match target.remove("message")? {
        Value::Object(message) => Some(message),
        _ => None,
    }
}

/// A snowflake given as a string in a JSON object, such as a message's `id`.
pub fn id_field(object: &Map<String, Value>, key: &str) -> Option<u64> {
    object.get(key)?.as_str()?.parse().ok()
}

/// Discord's message flag that sends without notifying anyone.
pub const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;

/// Splits text into what is code (inline or fenced) and what is not, in
/// order: `(is_code, part)`. Plugins that change wording leave code alone.
pub fn code_spans(text: &str) -> Vec<(bool, &str)> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let fence = if rest[start..].starts_with("```") { "```" } else { "`" };
        let Some(end) = rest[start + fence.len()..].find(fence) else { break };
        let end = start + fence.len() + end + fence.len();
        if start > 0 {
            parts.push((false, &rest[..start]));
        }
        parts.push((true, &rest[start..end]));
        rest = &rest[end..];
    }
    if !rest.is_empty() {
        parts.push((false, rest));
    }
    parts
}

/// `text` with `change` applied to everything outside code.
pub fn outside_code(text: &str, mut change: impl FnMut(&str) -> String) -> String {
    code_spans(text).into_iter().map(|(code, part)| if code { part.to_owned() } else { change(part) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_changed_and_other_fields_kept() {
        let body = r#"{"content":"hi","nonce":"1","flags":0}"#;
        let changed = edit_content(body, |text| Some(format!("{text}!"))).unwrap();
        let value: Value = serde_json::from_str(&changed).unwrap();
        assert_eq!(value["content"], "hi!");
        assert_eq!(value["nonce"], "1");
        assert_eq!(edit_content(body, |text| Some(text.to_owned())), None);
        assert_eq!(edit_content(r#"{"content":""}"#, |_| Some("x".into())), None);
    }

    #[test]
    fn clicked_messages_and_their_ids_are_read() {
        let message = clicked_message(r#"{"message":{"id":"175928847299117063","channel_id":"2"}}"#).unwrap();
        assert_eq!(id_field(&message, "id"), Some(175_928_847_299_117_063));
        assert_eq!(snowflake_millis(175_928_847_299_117_063), 1_462_015_105_796);
        assert!(clicked_message("{}").is_none());
        assert!(clicked_message("not json").is_none());
    }

    #[test]
    fn code_is_kept_apart() {
        assert_eq!(code_spans("a `b` c ```d``` e"), vec![(false, "a "), (true, "`b`"), (false, " c "), (true, "```d```"), (false, " e")]);
        assert_eq!(code_spans("a `b"), vec![(false, "a `b")]);
        assert_eq!(outside_code("x `x` x", |part| part.to_uppercase()), "X `x` X");
    }
}
