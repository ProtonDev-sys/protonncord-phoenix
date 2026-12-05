//! `protoncord.presence`: the activities the account shows.

use super::*;

pub const PRESENCE_INTERFACE_NAME: &str = "protoncord.presence";
pub const PRESENCE_INTERFACE_VERSION: u32 = 1;
/// A hook's answer: send the presence as it is.
pub const PRESENCE_PASS: u8 = 0;
/// A hook's answer: send the activities the JSON written to the sink lists.
pub const PRESENCE_CHANGE: u8 = 1;
/// The longest answer a hook may give.
pub const MAX_PRESENCE_OUTPUT: usize = 64 << 10;
/// The most activities a presence may have once hooks answer.
pub const MAX_PRESENCE_ACTIVITIES: usize = 16;

/// Called with each presence Phoenix sends to Discord's gateway, before it
/// leaves: `(user, account, json, sink)`. `json` is the presence as Phoenix
/// sends it (`status`, `since`, `activities`, `afk`), with what earlier hooks
/// changed. Returns `PRESENCE_PASS`, or `PRESENCE_CHANGE` having written
/// `{"activities": [...]}`, the activities to send instead.
pub type PresenceHookFn = unsafe extern "C" fn(*mut c_void, u64, PcStr, *const TextSinkV1) -> u8;
pub type PresenceSetHookFn = unsafe extern "C" fn(*mut c_void, Option<PresenceHookFn>, *mut c_void) -> Status;
pub type PresenceRefreshFn = unsafe extern "C" fn(*mut c_void) -> Status;
pub type PresenceGetFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;

#[repr(C)]
pub struct PresenceApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's hook; unloading removes
    /// it. Either sends the presence again.
    pub set_hook: PresenceSetHookFn,
    /// The hook's answers changed: the presence is sent again soon, through
    /// the hooks.
    pub refresh: PresenceRefreshFn,
    /// Writes the presence last sent, with the hooks' changes;
    /// `NOT_FOUND` before Phoenix has sent one.
    pub get: PresenceGetFn,
}

/// A presence about to be sent, as a hook sees it.
pub struct Presence<'a> {
    /// The account signed in.
    pub account: u64,
    /// The presence as JSON: `{"status": "online", "since": 0,
    /// "activities": [...], "afk": false}`.
    pub json: &'a str,
}

type BoxedPresenceHook = Box<dyn Fn(&Presence<'_>) -> Option<String> + Send + Sync>;

#[derive(Clone, Copy)]
pub struct PresenceHooks {
    table: *const PresenceApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for PresenceHooks {}
unsafe impl Sync for PresenceHooks {}

impl Host {
    pub fn presence(self) -> Result<PresenceHooks, Status> {
        let table = self.lookup::<PresenceApiV1>(PRESENCE_INTERFACE_NAME, PRESENCE_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<PresenceApiV1>()
                && (*table).version >= PRESENCE_INTERFACE_VERSION
                && (&raw const (*table).set_hook).cast::<Option<PresenceSetHookFn>>().read().is_some()
                && (&raw const (*table).refresh).cast::<Option<PresenceRefreshFn>>().read().is_some()
                && (&raw const (*table).get).cast::<Option<PresenceGetFn>>().read().is_some()
        };
        valid.then_some(PresenceHooks { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl PresenceHooks {
    /// Sets this plugin's hook: given each presence about to be sent, it
    /// returns `{"activities": [...]}` to send instead, or `None` to leave
    /// it. Phoenix's gateway waits for it, so it must be quick. Setting it
    /// sends the presence again.
    pub fn set(self, hook: impl Fn(&Presence<'_>) -> Option<String> + Send + Sync + 'static) -> Result<(), Status> {
        // The hook lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedPresenceHook = Box::into_raw(Box::new(Box::new(hook)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the hook's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_hook)(table.context, Some(presence_trampoline), user.cast()) })
    }

    /// Removes this plugin's hook and sends the presence again without it.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_hook)(table.context, None, ptr::null_mut()) })
    }

    /// Sends the presence again soon, through the hooks: call it when what
    /// the hook answers changes.
    pub fn refresh(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.refresh)(table.context) })
    }

    /// The presence last sent, with the hooks' changes.
    pub fn get(self) -> Result<String, Status> {
        let mut text = String::new();
        let sink = text_sink(&mut text);
        let table = unsafe { &*self.table };
        // SAFETY: the sink lives for this call.
        status_result(unsafe { (table.get)(table.context, &raw const sink) })?;
        Ok(text)
    }
}

unsafe extern "C" fn presence_trampoline(user: *mut c_void, account: u64, json: PcStr, sink: *const TextSinkV1) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the hook `PresenceHooks::set` registered; the
        // text and sink are lent for this call.
        let hook = unsafe { &*user.cast::<BoxedPresenceHook>() };
        let Ok(json) = (unsafe { json.as_str() }) else { return PRESENCE_PASS };
        let Some(answer) = hook(&Presence { account, json }) else { return PRESENCE_PASS };
        if sink.is_null() || answer.len() > MAX_PRESENCE_OUTPUT {
            return PRESENCE_PASS;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&answer)) };
        PRESENCE_CHANGE
    })
    .unwrap_or(PRESENCE_PASS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_laid_out_as_the_header_says() {
        assert_eq!(size_of::<PresenceApiV1>(), 40);
        assert_eq!(std::mem::offset_of!(PresenceApiV1, refresh), 24);
        assert_eq!(std::mem::offset_of!(PresenceApiV1, get), 32);
    }
}
