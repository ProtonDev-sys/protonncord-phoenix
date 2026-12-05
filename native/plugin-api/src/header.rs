//! `protoncord.header`: the author line above messages in Phoenix's chat.

use super::*;

pub const HEADER_INTERFACE_NAME: &str = "protoncord.header";
pub const HEADER_INTERFACE_VERSION: u32 = 1;
/// A decorator's answer: leave the author line as it is.
pub const HEADER_PASS: u8 = 0;
/// A decorator's answer: draw it as the JSON written to the sink says.
pub const HEADER_CHANGE: u8 = 1;
/// The longest answer a decorator may write.
pub const MAX_HEADER_OUTPUT: usize = 16 << 10;

/// Called with each message whose author line is about to be drawn, on a
/// host worker thread: `(user, channel, message, guild, json, sink)`.
/// `guild` is 0 outside a server. `json` describes the message (see
/// `docs/plugin-api.md`). Returns `HEADER_PASS`, or `HEADER_CHANGE` having
/// written a JSON object saying what to draw instead.
pub type HeaderFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type HeaderSetDecoratorFn = unsafe extern "C" fn(*mut c_void, Option<HeaderFn>, *mut c_void) -> Status;
pub type HeaderRefreshFn = unsafe extern "C" fn(*mut c_void) -> Status;

#[repr(C)]
pub struct HeaderApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's decorator; unloading
    /// removes it.
    pub set_decorator: HeaderSetDecoratorFn,
    /// The decorator's answers changed (its settings did): every author
    /// line shown is asked about again.
    pub refresh: HeaderRefreshFn,
}

/// A message whose author line is about to be drawn, as a decorator sees
/// it.
pub struct Headed<'a> {
    pub channel: u64,
    pub message: u64,
    /// The server, or 0.
    pub guild: u64,
    /// The message as JSON: what `protoncord.render` describes, and
    /// `name`, `time`, `pinned`, `nonce`, `webhook_id`, `utc_offset` and
    /// `color`.
    pub json: &'a str,
}

type BoxedDecorator = Box<dyn Fn(&Headed<'_>) -> Option<String> + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Header {
    table: *const HeaderApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Header {}
unsafe impl Sync for Header {}

impl Host {
    pub fn header(self) -> Result<Header, Status> {
        let table = self.lookup::<HeaderApiV1>(HEADER_INTERFACE_NAME, HEADER_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<HeaderApiV1>()
                && (*table).version >= HEADER_INTERFACE_VERSION
                && (&raw const (*table).set_decorator).cast::<Option<HeaderSetDecoratorFn>>().read().is_some()
                && (&raw const (*table).refresh).cast::<Option<HeaderRefreshFn>>().read().is_some()
        };
        valid.then_some(Header { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Header {
    /// Sets this plugin's decorator: given each message whose author line
    /// is about to be drawn, it returns the JSON object saying what to draw
    /// instead, or `None` to leave it. Its answer is kept until the message
    /// changes or [`Header::refresh`] is called, so it should depend on
    /// nothing else.
    pub fn set(self, decorator: impl Fn(&Headed<'_>) -> Option<String> + Send + Sync + 'static) -> Result<(), Status> {
        // The decorator lives until the plugin unloads; replacing it keeps
        // the old one, which the host may still be calling.
        let user: *mut BoxedDecorator = Box::into_raw(Box::new(Box::new(decorator)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the decorator's type and `user`
        // lives for as long as the plugin.
        status_result(unsafe { (table.set_decorator)(table.context, Some(header_trampoline), user.cast()) })
    }

    /// Removes this plugin's decorator.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_decorator)(table.context, None, ptr::null_mut()) })
    }

    /// Asks again about every author line shown, as the decorator's answers
    /// have changed.
    pub fn refresh(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.refresh)(table.context) })
    }
}

unsafe extern "C" fn header_trampoline(
    user: *mut c_void,
    channel: u64,
    message: u64,
    guild: u64,
    json: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the decorator `Header::set` registered; the text
        // and sink are lent for this call.
        let decorator = unsafe { &*user.cast::<BoxedDecorator>() };
        let Ok(json) = (unsafe { json.as_str() }) else { return HEADER_PASS };
        let Some(answer) = decorator(&Headed { channel, message, guild, json }) else { return HEADER_PASS };
        if sink.is_null() || answer.len() > MAX_HEADER_OUTPUT {
            return HEADER_PASS;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&answer)) };
        HEADER_CHANGE
    })
    .unwrap_or(HEADER_PASS)
}
