//! `protoncord.chat`: acting on the messages in Phoenix's chat as the user.

use super::*;

pub const CHAT_INTERFACE_NAME: &str = "protoncord.chat";
pub const CHAT_INTERFACE_VERSION: u32 = 1;
/// The longest edit a plugin may give, in bytes.
pub const MAX_CHAT_EDIT: usize = 16 * 1024;
/// Discord's message flag that hides a message's link embeds.
pub const MESSAGE_FLAG_SUPPRESS_EMBEDS: u64 = 1 << 2;
/// The most messages one `history` call gives.
pub const MAX_CHAT_HISTORY: u32 = 50;

pub type ChatEditMessageFn = unsafe extern "C" fn(*mut c_void, u64, u64, PcStr) -> Status;
pub type ChatJumpFn = unsafe extern "C" fn(*mut c_void, u64, u64) -> Status;
pub type ChatHistoryFn = unsafe extern "C" fn(*mut c_void, u64, PcStr, *const TextSinkV1) -> Status;
pub type ChatSearchFn = unsafe extern "C" fn(*mut c_void, u64, PcStr, *const TextSinkV1) -> Status;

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
    /// Appended in ABI 1.9: check `struct_size` first. Moves Phoenix's main
    /// view to `message` in `channel`, as a click on a reply's quote does,
    /// opening the channel first if it is not open; 0 for its newest
    /// messages. Phoenix shows the messages around any ID, so the channel's
    /// own ID shows its first messages. Returns once Phoenix has been asked.
    /// `OK`; `INVALID_ARGUMENT` for channel 0; `DENIED` without `discord:
    /// interface`; `UNSUPPORTED` when this build cannot move chat;
    /// `INVALID_STATE` before Phoenix has a window.
    pub jump: ChatJumpFn,
    /// Appended in ABI 1.9. Writes up to `MAX_CHAT_HISTORY` of a channel's
    /// messages as Discord's JSON array, newest first. `query` is a JSON
    /// object with at most one of `before`, `after` or `around` (a message
    /// ID, as a string or number) and `limit` (1 to 50, default 50); `{}`
    /// gives the newest. In a conversation Secure Messaging protects each
    /// message keeps only `id`, `channel_id`, `author`, `timestamp`,
    /// `edited_timestamp`, `type`, `flags` and `message_reference`. Blocks
    /// until Discord answers. Needs `messages: read`.
    pub history: ChatHistoryFn,
    /// Appended in ABI 1.9. Searches a channel's messages with Discord's
    /// search and writes `{"total_results", "messages": [...]}`, at most 25
    /// messages a page. `query` is a JSON object with any of `author_id`,
    /// `mentions` (user IDs), `sort_order` (`"desc"`, the default, or
    /// `"asc"`) and `offset`. Messages in protected conversations are
    /// trimmed as in `history`. `NOT_FOUND` when Discord's index is not
    /// ready. Needs `messages: read`.
    pub search: ChatSearchFn,
}

impl Host {
    pub fn chat(self) -> Result<Chat, Status> {
        let table = self.lookup::<ChatApiV1>(CHAT_INTERFACE_NAME, CHAT_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= std::mem::offset_of!(ChatApiV1, jump)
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

    /// Whether the host's table reaches `end`, the offset after a field.
    fn has(self, end: usize) -> bool {
        // SAFETY: the size prefix is always readable.
        unsafe { (*self.table).struct_size as usize >= end }
    }

    /// Moves Phoenix's main view to `message` in `channel` (0 for its newest
    /// messages, the channel's own ID for its first ones).
    pub fn jump(self, channel: u64, message: u64) -> Result<(), Status> {
        if !self.has(std::mem::offset_of!(ChatApiV1, history)) {
            return Err(UNSUPPORTED);
        }
        let table = unsafe { &*self.table };
        // SAFETY: the size covers `jump`.
        status_result(unsafe { (table.jump)(table.context, channel, message) })
    }

    /// Up to 50 of a channel's messages as Discord's JSON array, newest
    /// first; `query` as in [`ChatApiV1::history`], such as
    /// `{"after":"123","limit":50}`.
    pub fn history(self, channel: u64, query: &str) -> Result<String, Status> {
        if !self.has(std::mem::offset_of!(ChatApiV1, search)) {
            return Err(UNSUPPORTED);
        }
        let table = unsafe { &*self.table };
        collect_text(|sink| unsafe { (table.history)(table.context, channel, PcStr::from_borrowed(query), sink) })
    }

    /// Searches a channel's messages; `query` as in [`ChatApiV1::search`],
    /// such as `{"author_id":"123"}`.
    pub fn search(self, channel: u64, query: &str) -> Result<String, Status> {
        if !self.has(size_of::<ChatApiV1>()) {
            return Err(UNSUPPORTED);
        }
        let table = unsafe { &*self.table };
        collect_text(|sink| unsafe { (table.search)(table.context, channel, PcStr::from_borrowed(query), sink) })
    }
}

/// The text a host call writes to a sink, if it returns `OK`.
fn collect_text(call: impl FnOnce(*const TextSinkV1) -> Status) -> Result<String, Status> {
    unsafe extern "C" fn collect(context: *mut c_void, text: PcStr) {
        // SAFETY: `context` is the String below; the host lends `text` for
        // this call.
        let output = unsafe { &mut *context.cast::<String>() };
        if let Ok(text) = unsafe { text.as_str() } {
            output.push_str(text);
        }
    }
    let mut output = String::new();
    let sink = TextSinkV1 { context: (&raw mut output).cast(), write: collect };
    status_result(call(&sink))?;
    Ok(output)
}

/// `text` as a JSON string, quotes included.
pub(crate) fn json_string(text: &str) -> String {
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
