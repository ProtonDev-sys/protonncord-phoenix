//! `protoncord.lists`: the lists beside chat. For now the channel list of a
//! server: a plugin can show its channels under other names.

use super::*;

pub const LISTS_INTERFACE_NAME: &str = "protoncord.lists";
pub const LISTS_INTERFACE_VERSION: u32 = 1;
/// A namer's answer: leave the channel's name as it is.
pub const LISTS_PASS: u8 = 0;
/// A namer's answer: show the name written to the sink instead.
pub const LISTS_CHANGE: u8 = 1;
/// The longest name a namer may give, in bytes.
pub const MAX_CHANNEL_NAME: usize = 200;

/// Called with each channel the channel list is about to show under a name
/// it has not been asked about, on a host thread: `(user, channel, 0, 0,
/// json, sink)`. `json` is `{"id", "type", "name"}`: the channel's ID as a
/// string, Discord's channel type and the name the list would show.
/// Returns `LISTS_PASS`, or `LISTS_CHANGE` having written the name to show
/// instead: one line of at most `MAX_CHANNEL_NAME` bytes.
pub type ChannelNameFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type ListsSetChannelNamerFn = unsafe extern "C" fn(*mut c_void, Option<ChannelNameFn>, *mut c_void) -> Status;
pub type ListsRefreshFn = unsafe extern "C" fn(*mut c_void) -> Status;

#[repr(C)]
pub struct ListsApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's channel namer; unloading
    /// removes it.
    pub set_channel_namer: ListsSetChannelNamerFn,
    /// The namer's answers changed (its settings did): every channel is
    /// asked about again.
    pub refresh: ListsRefreshFn,
}

/// A channel the list is about to show, as a namer sees it.
pub struct ListedChannel<'a> {
    pub channel: u64,
    /// `{"id", "type", "name"}`.
    pub json: &'a str,
}

type BoxedNamer = Box<dyn Fn(&ListedChannel<'_>) -> Option<String> + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Lists {
    table: *const ListsApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Lists {}
unsafe impl Sync for Lists {}

impl Host {
    pub fn lists(self) -> Result<Lists, Status> {
        let table = self.lookup::<ListsApiV1>(LISTS_INTERFACE_NAME, LISTS_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ListsApiV1>()
                && (*table).version >= LISTS_INTERFACE_VERSION
                && (&raw const (*table).set_channel_namer).cast::<Option<ListsSetChannelNamerFn>>().read().is_some()
                && (&raw const (*table).refresh).cast::<Option<ListsRefreshFn>>().read().is_some()
        };
        valid.then_some(Lists { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Lists {
    /// Sets this plugin's channel namer: given a channel the list is about
    /// to show, it returns the name to show instead, or `None` to leave it.
    /// Its answer is kept until the channel's name changes or
    /// [`Lists::refresh`] is called, so it should depend on nothing else.
    pub fn set_channel_namer(self, namer: impl Fn(&ListedChannel<'_>) -> Option<String> + Send + Sync + 'static) -> Result<(), Status> {
        // The namer lives until the plugin unloads; replacing it keeps the
        // old one, which the host may still be calling.
        let user: *mut BoxedNamer = Box::into_raw(Box::new(Box::new(namer)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the namer's type and `user` lives
        // for as long as the plugin.
        status_result(unsafe { (table.set_channel_namer)(table.context, Some(namer_trampoline), user.cast()) })
    }

    /// Removes this plugin's channel namer.
    pub fn clear_channel_namer(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_channel_namer)(table.context, None, ptr::null_mut()) })
    }

    /// Asks again about every channel, as the namer's answers have changed.
    pub fn refresh(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.refresh)(table.context) })
    }
}

unsafe extern "C" fn namer_trampoline(
    user: *mut c_void,
    channel: u64,
    _message: u64,
    _guild: u64,
    json: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the namer `Lists::set_channel_namer`
        // registered; the text and sink are lent for this call.
        let namer = unsafe { &*user.cast::<BoxedNamer>() };
        let Ok(json) = (unsafe { json.as_str() }) else { return LISTS_PASS };
        let Some(answer) = namer(&ListedChannel { channel, json }) else { return LISTS_PASS };
        if sink.is_null() || answer.is_empty() || answer.len() > MAX_CHANNEL_NAME {
            return LISTS_PASS;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&answer)) };
        LISTS_CHANGE
    })
    .unwrap_or(LISTS_PASS)
}
