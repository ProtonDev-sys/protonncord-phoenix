//! `protoncord.chat`: acting on the messages in Phoenix's chat as the user.
//!
//! Edits go to Discord's API the way the host's other requests do
//! (`session::api`), as the signed-in account. Phoenix learns of them from
//! the gateway's `MESSAGE_UPDATE`, as it does of an edit made elsewhere.

use crate::{policy, session};
use protoncord_phoenix_api::{DENIED, ERROR, INVALID_ARGUMENT, INVALID_STATE, MAX_CHAT_EDIT, NOT_FOUND, OK, Status};
use serde_json::{Map, Value};

/// The longest text Discord takes in a message (with Nitro).
const MAX_CONTENT: usize = 4000;

/// The PATCH body for `edit`, a JSON object holding `content`, `flags` or
/// both and nothing else.
fn body(edit: &str) -> Result<(Map<String, Value>, bool), Status> {
    if edit.len() > MAX_CHAT_EDIT {
        return Err(INVALID_ARGUMENT);
    }
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(edit) else { return Err(INVALID_ARGUMENT) };
    if object.is_empty() || object.keys().any(|key| key != "content" && key != "flags") {
        return Err(INVALID_ARGUMENT);
    }
    let content = match object.get("content") {
        None => false,
        Some(Value::String(text)) if text.chars().count() <= MAX_CONTENT => true,
        Some(_) => return Err(INVALID_ARGUMENT),
    };
    if object.get("flags").is_some_and(|flags| flags.as_u64().is_none()) {
        return Err(INVALID_ARGUMENT);
    }
    Ok((object, content))
}

/// What Discord's answer means for the plugin.
fn status_of(http: u32) -> Status {
    match http {
        200..=299 => OK,
        400 => INVALID_ARGUMENT,
        401 | 403 => DENIED,
        404 => NOT_FOUND,
        _ => ERROR,
    }
}

/// Edits `message` in `channel` as the account.
pub(crate) fn edit_message(channel: u64, message: u64, edit: &str) -> Status {
    if channel == 0 || message == 0 {
        return INVALID_ARGUMENT;
    }
    let (object, content) = match body(edit) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let Some(account) = session::account() else { return INVALID_STATE };
    // New text in a protected conversation would leave unencrypted.
    if content && policy::is_protected(account, channel) {
        crate::log("chat", "WARN", "refused a plugin's edit in a protected conversation");
        return DENIED;
    }
    let body = Value::Object(object).to_string();
    match session::api("PATCH", &format!("/channels/{channel}/messages/{message}"), Some(&body)) {
        Ok((http, _)) => {
            let status = status_of(http);
            if status == OK {
                crate::log("chat", "INFO", "a plugin edited a message");
            } else {
                crate::log("chat", "WARN", &format!("Discord refused a plugin's edit with HTTP {http}"));
            }
            status
        }
        Err(why) => {
            crate::log("chat", "WARN", &format!("a plugin's edit did not reach Discord: {why}"));
            ERROR
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_text_and_flags_may_change() {
        assert!(matches!(body(r#"{"content":"hi"}"#), Ok((_, true))));
        assert!(matches!(body(r#"{"flags":0}"#), Ok((_, false))));
        assert!(matches!(body(r#"{"content":"hi","flags":4}"#), Ok((_, true))));
        for refused in [r#"{}"#, r#"[]"#, "", r#"{"embeds":[]}"#, r#"{"content":1}"#, r#"{"flags":-1}"#, r#"{"flags":"4"}"#] {
            assert_eq!(body(refused).err(), Some(INVALID_ARGUMENT), "{refused}");
        }
        let long = format!(r#"{{"content":"{}"}}"#, "x".repeat(MAX_CONTENT + 1));
        assert_eq!(body(&long).err(), Some(INVALID_ARGUMENT));
    }

    #[test]
    fn discord_answers_become_statuses() {
        assert_eq!(status_of(200), OK);
        assert_eq!(status_of(403), DENIED);
        assert_eq!(status_of(404), NOT_FOUND);
        assert_eq!(status_of(500), ERROR);
    }
}
