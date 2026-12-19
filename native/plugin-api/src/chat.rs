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
/// The longest text of a local message, in bytes.
pub const MAX_LOCAL_TEXT: usize = 4000;

pub type ChatEditMessageFn = unsafe extern "C" fn(*mut c_void, u64, u64, PcStr) -> Status;
pub type ChatJumpFn = unsafe extern "C" fn(*mut c_void, u64, u64) -> Status;
pub type ChatHistoryFn = unsafe extern "C" fn(*mut c_void, u64, PcStr, *const TextSinkV1) -> Status;
pub type ChatSearchFn = unsafe extern "C" fn(*mut c_void, u64, PcStr, *const TextSinkV1) -> Status;
pub type ChatShowLocalFn = unsafe extern "C" fn(*mut c_void, u64, PcStr, *mut u64) -> Status;
pub type ChatUpdateLocalFn = unsafe extern "C" fn(*mut c_void, u64, u64, PcStr) -> Status;
pub type ChatHideLocalFn = unsafe extern "C" fn(*mut c_void, u64, u64) -> Status;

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
    /// Appended in ABI 1.9 after `search`: check `struct_size`. Shows a message in `channel` that
    /// only this client has, as Discord shows an app's answer for the user
    /// alone: "Only you can see this", with Dismiss. Discord never gets it.
    /// `local` is a JSON object with `content`, its text (1 to
    /// `MAX_LOCAL_TEXT` bytes, markdown as in any message), and optionally
    /// `name`, who it is shown from (1 to 32 characters; the plugin's name
    /// otherwise). Writes its ID. Phoenix shows it with the next gateway
    /// dispatch, within a second or two. Needs `messages: display`.
    /// `UNSUPPORTED` on a build whose gateway handlers were not found.
    pub show_local: ChatShowLocalFn,
    /// Appended with `show_local`. Gives one of the plugin's local messages
    /// new `content` and/or `name`, as JSON as for `show_local`; no
    /// "(edited)" shows. `NOT_FOUND` for one it does not know, `DENIED` for
    /// another plugin's. Needs `messages: display`.
    pub update_local: ChatUpdateLocalFn,
    /// Appended with `show_local`. Takes one of the plugin's local messages
    /// out of chat. Needs `messages: display`.
    pub hide_local: ChatHideLocalFn,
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
        if !self.has(std::mem::offset_of!(ChatApiV1, show_local)) {
            return Err(UNSUPPORTED);
        }
        let table = unsafe { &*self.table };
        collect_text(|sink| unsafe { (table.search)(table.context, channel, PcStr::from_borrowed(query), sink) })
    }

    /// Shows `text` in `channel` to the user alone, from `name` (empty for
    /// the plugin's name), as an app's ephemeral answer; its ID.
    pub fn show_local(self, channel: u64, name: &str, text: &str) -> Result<u64, Status> {
        if !self.has(size_of::<ChatApiV1>()) {
            return Err(UNSUPPORTED);
        }
        let mut local = format!("{{\"content\":{}", json_string(text));
        if !name.is_empty() {
            local.push_str(&format!(",\"name\":{}", json_string(name)));
        }
        local.push('}');
        let table = unsafe { &*self.table };
        let mut message = 0u64;
        // SAFETY: the size covers `show_local`; the text lives for the call.
        status_result(unsafe { (table.show_local)(table.context, channel, PcStr::from_borrowed(&local), &mut message) })?;
        Ok(message)
    }

    /// Gives one of the plugin's local messages new text.
    pub fn update_local(self, channel: u64, message: u64, text: &str) -> Result<(), Status> {
        if !self.has(size_of::<ChatApiV1>()) {
            return Err(UNSUPPORTED);
        }
        let local = format!("{{\"content\":{}}}", json_string(text));
        let table = unsafe { &*self.table };
        // SAFETY: as in `show_local`.
        status_result(unsafe { (table.update_local)(table.context, channel, message, PcStr::from_borrowed(&local)) })
    }

    /// Takes one of the plugin's local messages out of chat.
    pub fn hide_local(self, channel: u64, message: u64) -> Result<(), Status> {
        if !self.has(size_of::<ChatApiV1>()) {
            return Err(UNSUPPORTED);
        }
        let table = unsafe { &*self.table };
        // SAFETY: the size covers `hide_local`.
        status_result(unsafe { (table.hide_local)(table.context, channel, message) })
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
