//! `protoncord.events`: what Discord's gateway tells Phoenix, and
//! notifications.

use super::*;

pub const EVENTS_INTERFACE_NAME: &str = "protoncord.events";
pub const EVENTS_INTERFACE_VERSION: u32 = 1;

/// A message arrived: `text` is its content, `user` its author.
pub const EVENT_MESSAGE_CREATE: u32 = 1;
/// A message was edited: `text` is the new content and `previous` what
/// Phoenix showed before.
pub const EVENT_MESSAGE_UPDATE: u32 = 2;
/// A message was deleted: `previous` is the content Phoenix had and `user`
/// its author, when Phoenix had the message. A bulk delete arrives as one
/// event a message.
pub const EVENT_MESSAGE_DELETE: u32 = 3;
/// `user` started typing in `channel`.
pub const EVENT_TYPING_START: u32 = 4;
/// `user`'s status changed: `text` is `online`, `idle`, `dnd` or `offline`.
pub const EVENT_PRESENCE_UPDATE: u32 = 5;
/// A friend, a friend request or a block was added for `user`; `text` is
/// their name.
pub const EVENT_RELATIONSHIP_ADD: u32 = 6;
/// A friend, a friend request or a block with `user` ended; `text` is the
/// name Phoenix knew them by.
pub const EVENT_RELATIONSHIP_REMOVE: u32 = 7;
/// The account left or was removed from `guild`, or it became unavailable
/// (`"unavailable": true` in the JSON); `text` is its name, when known.
pub const EVENT_GUILD_REMOVE: u32 = 8;
/// `user` was added to the group DM `channel`; `text` is their name.
pub const EVENT_CHANNEL_RECIPIENT_ADD: u32 = 9;
/// `user` left or was removed from the group DM `channel`; `text` is their
/// name.
pub const EVENT_CHANNEL_RECIPIENT_REMOVE: u32 = 10;
/// `channel` was deleted, or the account left or was removed from the
/// group DM; `text` is its name.
pub const EVENT_CHANNEL_DELETE: u32 = 11;
/// `user` joined, left or moved voice: `channel` is the voice channel now,
/// 0 once they left it; `text` is their name, when the host knows it.
/// `previous` is the channel they were in, as an ID (`0` for none), when
/// the host saw it since `EVENT_READY`.
pub const EVENT_VOICE_STATE: u32 = 12;
/// A call started in the DM or group DM `channel`.
pub const EVENT_CALL_CREATE: u32 = 13;
/// The account read `channel` up to `message`, here or on another device.
pub const EVENT_READ_STATE: u32 = 14;
/// The account is connected and the host knows its friends, conversations
/// and servers: [`Events::list`] has them. A subscription made later gets
/// one at once. `json` is empty.
pub const EVENT_READY: u32 = 15;
/// The newest kind there is.
pub const EVENT_LAST: u32 = EVENT_READY;

/// What [`Events::lookup`] and [`Events::list`] describe.
pub const NAMED_USER: u32 = 1;
pub const NAMED_CHANNEL: u32 = 2;
pub const NAMED_GUILD: u32 = 3;

/// Every kind at once.
pub const EVENTS_ALL: u64 = (1 << EVENT_LAST) - 1;

/// The bit of a kind in a subscription.
pub const fn event_bit(kind: u32) -> u64 {
    1 << (kind - 1)
}

/// `previous` holds what Phoenix had; without it, Phoenix did not have the
/// message.
pub const EVENT_PREVIOUS_KNOWN: u32 = 1;

/// One event, as the host lends it to a handler.
#[repr(C)]
pub struct EventV1 {
    pub struct_size: u32,
    /// `EVENT_*`.
    pub kind: u32,
    /// The account it came to.
    pub account: PcId,
    /// The conversation, or 0.
    pub channel: PcId,
    /// The server, or 0 outside one.
    pub guild: PcId,
    /// The author, typer, friend or member it is about, or 0.
    pub user: PcId,
    /// The message it is about, or 0.
    pub message: PcId,
    /// `EVENT_PREVIOUS_KNOWN`.
    pub flags: u32,
    pub reserved: u32,
    /// Message content, a status or a name, by kind.
    pub text: PcStr,
    /// What a message said before an edit or delete.
    pub previous: PcStr,
    /// The event's data as Discord sent it (`d`).
    pub json: PcStr,
}

/// Called with each event a plugin subscribed to, in the order Phoenix
/// applied them, on a host thread of the plugin's own.
pub type EventFn = unsafe extern "C" fn(*mut c_void, *const EventV1) -> Status;
pub type EventsSubscribeFn = unsafe extern "C" fn(*mut c_void, u64, Option<EventFn>, *mut c_void) -> Status;
pub type EventsNotifyFn = unsafe extern "C" fn(*mut c_void, PcStr, PcStr, PcStr, u32) -> Status;
pub type EventsLookupFn = unsafe extern "C" fn(*mut c_void, u32, PcId, *const TextSinkV1) -> Status;
pub type EventsListFn = unsafe extern "C" fn(*mut c_void, u32, *const TextSinkV1) -> Status;
pub type EventsSetNotificationRulesFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;

#[repr(C)]
pub struct EventsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Replaces this plugin's subscription: the kinds, as `event_bit`s,
    /// and the handler. No kinds or no handler ends it; so does unloading.
    pub subscribe: EventsSubscribeFn,
    /// Shows a notification with a title and a body and, with `volume`
    /// above 0, plays one of Windows' sounds by its file name.
    pub notify: EventsNotifyFn,
    /// Appended in 1.9 after the first two: hosts whose table is
    /// [`EVENTS_V1_FIRST_SIZE`] bytes do not have them.
    /// Writes what the host knows of one user, conversation or server
    /// (`NAMED_*`) as JSON.
    pub lookup: EventsLookupFn,
    /// Writes the account's relationships, private conversations or servers
    /// (`NAMED_*`) as a JSON array.
    pub list: EventsListFn,
    /// Appended in 1.9 after `list`: hosts whose table is
    /// [`EVENTS_V1_NAMES_SIZE`] bytes or less do not have it.
    /// Replaces this plugin's rules for Phoenix's own notifications.
    pub set_notification_rules: EventsSetNotificationRulesFn,
}

/// The table's size once `lookup` and `list` were appended.
pub const EVENTS_V1_NAMES_SIZE: usize = 48;

/// The table's size before `lookup` and `list` were appended.
pub const EVENTS_V1_FIRST_SIZE: usize = 32;

/// One event, as a handler sees it.
pub struct Event<'a> {
    pub kind: u32,
    pub account: u64,
    pub channel: u64,
    pub guild: u64,
    pub user: u64,
    pub message: u64,
    pub text: &'a str,
    /// What the message said before an edit or delete, if Phoenix had it.
    pub previous: Option<&'a str>,
    pub json: &'a str,
}

type BoxedEventHandler = Box<dyn Fn(&Event<'_>) + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Events {
    table: *const EventsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Events {}
unsafe impl Sync for Events {}

impl Host {
    pub fn events(self) -> Result<Events, Status> {
        let table = self.lookup::<EventsApiV1>(EVENTS_INTERFACE_NAME, EVENTS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= EVENTS_V1_FIRST_SIZE
                && (*table).version >= EVENTS_INTERFACE_VERSION
                && (&raw const (*table).subscribe).cast::<Option<EventsSubscribeFn>>().read().is_some()
                && (&raw const (*table).notify).cast::<Option<EventsNotifyFn>>().read().is_some()
        };
        valid.then_some(Events { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Events {
    /// Subscribes to `kinds` (`event_bit`s ORed together), replacing any
    /// earlier subscription. Events arrive in order, one at a time, on a
    /// host thread of this plugin's own; Phoenix does not wait for them.
    pub fn subscribe(self, kinds: u64, handler: impl Fn(&Event<'_>) + Send + Sync + 'static) -> Result<(), Status> {
        // The handler lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedEventHandler = Box::into_raw(Box::new(Box::new(handler)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the handler's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.subscribe)(table.context, kinds, Some(event_trampoline), user.cast()) })
    }

    /// Ends this plugin's subscription.
    pub fn unsubscribe(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.subscribe)(table.context, 0, None, std::ptr::null_mut()) })
    }

    /// Shows a notification. With `volume` above 0, also plays `sound`, one
    /// of the sounds in Windows' Media folder by its file name, such as
    /// `Windows Notify.wav`.
    pub fn notify(self, title: &str, body: &str, sound: &str, volume: u32) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe {
            (table.notify)(
                table.context,
                PcStr::from_borrowed(title),
                PcStr::from_borrowed(body),
                PcStr::from_borrowed(sound),
                volume,
            )
        })
    }

    /// What the host knows of one user, conversation or server (`NAMED_*`),
    /// as JSON:
    /// - a user: `{"id", "name", "username", "bot", "relationship", "nickname"}`;
    /// - a conversation: `{"id", "name", "type", "guild", "recipients"}`;
    /// - a server: `{"id", "name"}`.
    ///
    /// `NOT_FOUND` when the host has not seen it. Needs
    /// `account: conversations`.
    pub fn lookup(self, kind: u32, id: u64) -> Result<String, Status> {
        self.reaches(std::mem::offset_of!(EventsApiV1, lookup))?;
        let mut text = String::new();
        let sink = text_sink(&mut text);
        let table = unsafe { &*self.table };
        // SAFETY: the host's table has `lookup`; the sink lives for this call.
        status_result(unsafe { (table.lookup)(table.context, kind, id, &raw const sink) })?;
        Ok(text)
    }

    /// The account's relationships (`NAMED_USER`), private conversations
    /// (`NAMED_CHANNEL`) or servers (`NAMED_GUILD`), as a JSON array of what
    /// [`lookup`](Self::lookup) writes. Complete once `EVENT_READY` came.
    /// Needs `account: conversations`.
    pub fn list(self, kind: u32) -> Result<String, Status> {
        self.reaches(std::mem::offset_of!(EventsApiV1, list))?;
        let mut text = String::new();
        let sink = text_sink(&mut text);
        let table = unsafe { &*self.table };
        // SAFETY: the host's table has `list`; the sink lives for this call.
        status_result(unsafe { (table.list)(table.context, kind, &raw const sink) })?;
        Ok(text)
    }

    /// Replaces this plugin's rules for Phoenix's own notifications, sounds
    /// and unread badges, as JSON: `{"silence": ["user id", ...], "once":
    /// {"dms": true, "groups": false}}`. Silenced users' messages do none of
    /// the three; a conversation under `once` notifies for its first
    /// message until the account reads it or writes in it. `{}` clears
    /// them, and so does unloading. Needs `discord: notifications`.
    pub fn set_notification_rules(self, rules: &str) -> Result<(), Status> {
        self.reaches(std::mem::offset_of!(EventsApiV1, set_notification_rules))?;
        let table = unsafe { &*self.table };
        // SAFETY: the host's table has the function; the text lives for this call.
        status_result(unsafe { (table.set_notification_rules)(table.context, PcStr::from_borrowed(rules)) })
    }

    /// Whether the host's table has the appended field at `offset`.
    fn reaches(self, offset: usize) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        if (table.struct_size as usize) < offset + size_of::<usize>() {
            return Err(UNSUPPORTED);
        }
        Ok(())
    }
}

unsafe extern "C" fn event_trampoline(user: *mut c_void, event: *const EventV1) -> Status {
    catch_boundary(|| {
        if event.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: `user` is the handler `Events::subscribe` registered; the
        // event is lent for this call.
        let (handler, event) = unsafe { (&*user.cast::<BoxedEventHandler>(), &*event) };
        if (event.struct_size as usize) < size_of::<EventV1>() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the host lends the strings with the event.
        let text = |value: PcStr| unsafe { value.as_str() }.unwrap_or_default();
        handler(&Event {
            kind: event.kind,
            account: event.account,
            channel: event.channel,
            guild: event.guild,
            user: event.user,
            message: event.message,
            text: text(event.text),
            previous: (event.flags & EVENT_PREVIOUS_KNOWN != 0).then(|| text(event.previous)),
            json: text(event.json),
        });
        OK
    })
    .unwrap_or(PLUGIN_PANICKED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_layout_matches_the_header() {
        assert_eq!(size_of::<EventV1>(), 104);
        assert_eq!(size_of::<EventsApiV1>(), 56);
        assert_eq!(std::mem::offset_of!(EventsApiV1, lookup), EVENTS_V1_FIRST_SIZE);
        assert_eq!(std::mem::offset_of!(EventsApiV1, set_notification_rules), EVENTS_V1_NAMES_SIZE);
        assert_eq!(event_bit(EVENT_MESSAGE_CREATE), 1);
        assert_eq!(EVENTS_ALL.count_ones(), EVENT_LAST);
    }
}
