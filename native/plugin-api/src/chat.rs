//! `protoncord.chat`: acting on the messages in Phoenix's chat as the user.

use super::*;

pub const CHAT_INTERFACE_NAME: &str = "protoncord.chat";
pub const CHAT_INTERFACE_VERSION: u32 = 1;
/// The longest edit a plugin may give, in bytes.
pub const MAX_CHAT_EDIT: usize = 16 * 1024;
/// Discord's message flag that hides a message's link embeds.
pub const MESSAGE_FLAG_SUPPRESS_EMBEDS: u64 = 1 << 2;

pub type ChatEditMessageFn = unsafe extern "C" fn(*mut c_void, u64, u64, PcStr) -> Status;

#[repr(C)]
pub struct ChatApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Edits a message as the account: `edit` is a JSON object with
    /// `content` (the new text) and/or `flags` (the message's flags, such as
    /// with or without `MESSAGE_FLAG_SUPPRESS_EMBEDS`). Discord decides what
    /// may change: the text only of the account's own messages. Blocks until
    /// Discord answers. `OK`; `INVALID_ARGUMENT` for an edit the host cannot
    /// read; `DENIED` without `messages: send`, for new text in a
    /// conversation Secure Messaging protects, or when Discord refuses;
    /// `NOT_FOUND` when Discord knows no such message; `ERROR` otherwise.
    pub edit_message: ChatEditMessageFn,
}

impl Host {
    pub fn chat(self) -> Result<Chat, Status> {
        let table = self.lookup::<ChatApiV1>(CHAT_INTERFACE_NAME, CHAT_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ChatApiV1>()
                && (*table).version >= CHAT_INTERFACE_VERSION
                && (&raw const (*table).edit_message).cast::<Option<ChatEditMessageFn>>().read().is_some()
        };
        valid.then_some(Chat { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Chat {
    table: *const ChatApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Chat {}
unsafe impl Sync for Chat {}

impl Chat {
    /// Edits a message as the account with a JSON object such as
    /// `{"content": "new text"}` or `{"flags": 0}`.
    pub fn edit_message(self, channel: u64, message: u64, edit: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        // SAFETY: the text lives for this call.
        status_result(unsafe { (table.edit_message)(table.context, channel, message, PcStr::from_borrowed(edit)) })
    }

    /// Replaces the text of one of the account's messages.
    pub fn edit_content(self, channel: u64, message: u64, content: &str) -> Result<(), Status> {
        let edit = format!("{{\"content\":{}}}", json_string(content));
        self.edit_message(channel, message, &edit)
    }

    /// Sets a message's flags, such as to show or hide its link embeds.
    pub fn set_flags(self, channel: u64, message: u64, flags: u64) -> Result<(), Status> {
        self.edit_message(channel, message, &format!("{{\"flags\":{flags}}}"))
    }
}

/// `text` as a JSON string, quotes included.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn text_is_quoted_as_json() {
        assert_eq!(super::json_string("a \"b\"\n\\ \u{1}"), r#""a \"b\"\n\\ \u0001""#);
    }
}
