//! `protoncord.actions`: things a plugin does, or looks up, as the
//! signed-in account through Discord's API: posting a message, pinning one,
//! the members of a conversation, friend invites, what Spotify is playing,
//! and requests of its own. Each call waits for Discord's answer, so call
//! them from a task or a handler of the plugin's own, never from a
//! command's `run`.

use super::*;

pub const ACTIONS_INTERFACE_NAME: &str = "protoncord.actions";
pub const ACTIONS_INTERFACE_VERSION: u32 = 1;
/// `post`: the message pings no one, the author of the message it replies
/// to included.
pub const POST_NO_PINGS: u32 = 1;
/// The longest text `post` sends.
pub const MAX_POST_TEXT: usize = 4000;
/// `pin`: unpin the message.
pub const PIN_REMOVE: u32 = 0;
/// `pin`: pin the message.
pub const PIN_ADD: u32 = 1;
/// `pin`: pin the message if it is not pinned, else unpin it.
pub const PIN_TOGGLE: u32 = 2;
/// `friend_invites`: list the account's friend invites.
pub const FRIEND_INVITES_LIST: u32 = 0;
/// `friend_invites`: make a new friend invite.
pub const FRIEND_INVITES_CREATE: u32 = 1;
/// `friend_invites`: revoke the friend invite whose code is given, or all
/// of them when the code is empty.
/// `NOT_FOUND` when the code is not one of the account's friend invites.
pub const FRIEND_INVITES_REVOKE: u32 = 2;
/// The longest path `request` takes, query included.
pub const MAX_API_PATH: usize = 2048;
/// The largest body `request` sends.
pub const MAX_API_BODY: usize = 1 << 20;

/// `(context, channel, text, reply_to, flags, message)`: posts `text` in
/// `channel` as the user, as a reply to `reply_to` unless it is 0, and
/// writes the new message's ID. Needs `messages: send`; `DENIED` in a
/// conversation Secure Messaging protects.
pub type ActionsPostFn = unsafe extern "C" fn(*mut c_void, PcId, PcStr, PcId, u32, *mut PcId) -> Status;
/// `(context, channel, message, action, pinned)`: a `PIN_*` action, then
/// whether the message is pinned now. Needs `messages: manage`.
pub type ActionsPinFn = unsafe extern "C" fn(*mut c_void, PcId, PcId, u32, *mut u8) -> Status;
/// `(context, channel, sink)`: the people in a conversation, as a JSON
/// array of `{"id", "name", "bot"}`. Needs `account: conversations`.
pub type ActionsMembersFn = unsafe extern "C" fn(*mut c_void, PcId, *const TextSinkV1) -> Status;
/// `(context, action, code, sink)`: a `FRIEND_INVITES_*` action, then
/// Discord's answer as JSON. Needs `account: friends`.
pub type ActionsFriendInvitesFn = unsafe extern "C" fn(*mut c_void, u32, PcStr, *const TextSinkV1) -> Status;
/// `(context, sink)`: the track Spotify is playing for the account, as JSON.
/// Needs `account: activity`.
pub type ActionsNowPlayingFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;
/// `(context, method, path, body, http_status, sink)`: a request to
/// Discord's API as the user. `path` starts after the API's version, as
/// `/users/@me`, and may end in a query; `body` is JSON or empty. Writes
/// Discord's HTTP status and its answer, whatever the status. Needs
/// `api: any`. `DENIED` for a request that signs in, changes what keeps the
/// account the user's or spends money, and for one that would write to a
/// conversation Secure Messaging protects.
pub type ActionsRequestFn =
    unsafe extern "C" fn(*mut c_void, PcStr, PcStr, PcStr, *mut u32, *const TextSinkV1) -> Status;

#[repr(C)]
pub struct ActionsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub post: ActionsPostFn,
    pub pin: ActionsPinFn,
    pub members: ActionsMembersFn,
    pub friend_invites: ActionsFriendInvitesFn,
    pub now_playing: ActionsNowPlayingFn,
    /// Appended after `now_playing`: check `struct_size`.
    pub request: ActionsRequestFn,
}

impl Host {
    pub fn actions(self) -> Result<Actions, Status> {
        let table = self.lookup::<ActionsApiV1>(ACTIONS_INTERFACE_NAME, ACTIONS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= std::mem::offset_of!(ActionsApiV1, request)
                && (*table).version >= ACTIONS_INTERFACE_VERSION
                && (&raw const (*table).post).cast::<Option<ActionsPostFn>>().read().is_some()
                && (&raw const (*table).pin).cast::<Option<ActionsPinFn>>().read().is_some()
                && (&raw const (*table).members).cast::<Option<ActionsMembersFn>>().read().is_some()
                && (&raw const (*table).friend_invites).cast::<Option<ActionsFriendInvitesFn>>().read().is_some()
                && (&raw const (*table).now_playing).cast::<Option<ActionsNowPlayingFn>>().read().is_some()
        };
        valid.then_some(Actions { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Actions {
    table: *const ActionsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Actions {}
unsafe impl Sync for Actions {}

impl Actions {
    /// Posts `text` in `channel` as the user, replying to `reply_to` unless
    /// it is 0. `POST_NO_PINGS` in `flags` pings no one. Returns the new
    /// message's ID.
    pub fn post(self, channel: u64, text: &str, reply_to: u64, flags: u32) -> Result<u64, Status> {
        let table = unsafe { &*self.table };
        let mut message = 0;
        // SAFETY: the text lives for the call.
        status_result(unsafe {
            (table.post)(table.context, channel, PcStr::from_borrowed(text), reply_to, flags, &raw mut message)
        })?;
        Ok(message)
    }

    /// Pins, unpins or toggles a message (`PIN_*`); returns whether it is
    /// pinned now.
    pub fn pin(self, channel: u64, message: u64, action: u32) -> Result<bool, Status> {
        let table = unsafe { &*self.table };
        let mut pinned = 0;
        status_result(unsafe { (table.pin)(table.context, channel, message, action, &raw mut pinned) })?;
        Ok(pinned != 0)
    }

    /// The people in a conversation, as a JSON array of `{"id", "name",
    /// "bot", "roles"}`: a DM's or group DM's recipients, or the members
    /// Phoenix has been sent of a channel's server. A server's own ID gives
    /// its members too.
    pub fn members(self, channel: u64) -> Result<String, Status> {
        let table = unsafe { &*self.table };
        let mut text = String::new();
        let sink = text_sink(&mut text);
        status_result(unsafe { (table.members)(table.context, channel, &raw const sink) })?;
        Ok(text)
    }

    /// A `FRIEND_INVITES_*` action; returns Discord's answer as JSON.
    pub fn friend_invites(self, action: u32, code: &str) -> Result<String, Status> {
        let table = unsafe { &*self.table };
        let mut text = String::new();
        let sink = text_sink(&mut text);
        status_result(unsafe {
            (table.friend_invites)(table.context, action, PcStr::from_borrowed(code), &raw const sink)
        })?;
        Ok(text)
    }

    /// The track Spotify is playing for the account, as JSON: `name`,
    /// `url`, `album` (`name`, `url`) and `artists` (each `name`, `url`).
    /// `NOT_FOUND` when nothing is playing; `INVALID_STATE` when no Spotify
    /// account is linked.
    pub fn now_playing(self) -> Result<String, Status> {
        let table = unsafe { &*self.table };
        let mut text = String::new();
        let sink = text_sink(&mut text);
        status_result(unsafe { (table.now_playing)(table.context, &raw const sink) })?;
        Ok(text)
    }

    /// A request to Discord's API as the user: `method` is `GET`, `POST`,
    /// `PUT`, `PATCH` or `DELETE`; `path` starts after the API's version,
    /// as `/users/@me`, and may end in a query; `body` is JSON. Returns
    /// Discord's HTTP status and its answer, whatever the status: an error
    /// is a call that was not made. `DENIED` for a request that signs in,
    /// changes what keeps the account the user's or spends money, and for
    /// one that would write to a conversation Secure Messaging protects.
    /// `UNSUPPORTED` on a host from before it was added.
    pub fn request(self, method: &str, path: &str, body: Option<&str>) -> Result<(u32, String), Status> {
        let table = unsafe { &*self.table };
        if (table.struct_size as usize) < size_of::<ActionsApiV1>() {
            return Err(UNSUPPORTED);
        }
        let (mut answered, mut text) = (0, String::new());
        let sink = text_sink(&mut text);
        // SAFETY: the strings live for the call; the table was size-checked.
        status_result(unsafe {
            (table.request)(
                table.context,
                PcStr::from_borrowed(method),
                PcStr::from_borrowed(path),
                PcStr::from_borrowed(body.unwrap_or_default()),
                &raw mut answered,
                &raw const sink,
            )
        })?;
        Ok((answered, text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_has_the_c_layout() {
        assert_eq!(std::mem::offset_of!(ActionsApiV1, post), 16);
        assert_eq!(std::mem::offset_of!(ActionsApiV1, now_playing), 48);
        assert_eq!(std::mem::offset_of!(ActionsApiV1, request), 56);
        assert_eq!(size_of::<ActionsApiV1>(), 64);
    }
}
