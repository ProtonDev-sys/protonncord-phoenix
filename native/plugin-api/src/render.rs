//! `protoncord.render`: how messages are drawn in Phoenix's chat.

use super::*;

pub const RENDER_INTERFACE_NAME: &str = "protoncord.render";
pub const RENDER_INTERFACE_VERSION: u32 = 1;
/// A renderer's answer: draw the message as it is.
pub const RENDER_PASS: u8 = 0;
/// A renderer's answer: draw it as the JSON written to the sink says.
pub const RENDER_CHANGE: u8 = 1;
/// The longest answer a renderer may write.
pub const MAX_RENDER_OUTPUT: usize = 64 << 10;

/// Called with each message about to be drawn, on a host worker thread:
/// `(user, channel, message, guild, json, sink)`. `guild` is 0 outside a
/// server. `json` describes the message (see `docs/plugin-api.md`). Returns
/// `RENDER_PASS`, or `RENDER_CHANGE` having written a JSON object saying
/// what to draw instead.
pub type RenderFn = unsafe extern "C" fn(*mut c_void, u64, u64, u64, PcStr, *const TextSinkV1) -> u8;
pub type RenderSetRendererFn = unsafe extern "C" fn(*mut c_void, Option<RenderFn>, *mut c_void) -> Status;
pub type RenderRefreshFn = unsafe extern "C" fn(*mut c_void) -> Status;

#[repr(C)]
pub struct RenderApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    /// Sets, or with `None` removes, this plugin's renderer; unloading
    /// removes it.
    pub set_renderer: RenderSetRendererFn,
    /// The renderer's answers changed (its settings did): every message
    /// shown is asked about again.
    pub refresh: RenderRefreshFn,
}

/// A message about to be drawn, as a renderer sees it.
pub struct Shown<'a> {
    pub channel: u64,
    pub message: u64,
    /// The server, or 0.
    pub guild: u64,
    /// The message as JSON: `id`, `channel_id`, `guild_id`, `author`
    /// (`id`, `username`, `global_name`, `bot`), `content`, `type`,
    /// `flags`, `timestamp`, `attachments` and `embeds`.
    pub json: &'a str,
}

type BoxedRenderer = Box<dyn Fn(&Shown<'_>) -> Option<String> + Send + Sync>;

#[derive(Clone, Copy)]
pub struct Render {
    table: *const RenderApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Render {}
unsafe impl Sync for Render {}

impl Host {
    pub fn render(self) -> Result<Render, Status> {
        let table = self.lookup::<RenderApiV1>(RENDER_INTERFACE_NAME, RENDER_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<RenderApiV1>()
                && (*table).version >= RENDER_INTERFACE_VERSION
                && (&raw const (*table).set_renderer).cast::<Option<RenderSetRendererFn>>().read().is_some()
                && (&raw const (*table).refresh).cast::<Option<RenderRefreshFn>>().read().is_some()
        };
        valid.then_some(Render { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

impl Render {
    /// Sets this plugin's renderer: given each message about to be drawn,
    /// it returns the JSON object saying what to draw instead, or `None` to
    /// leave it. Its answer is kept until the message changes or
    /// [`Render::refresh`] is called, so it should depend on nothing else.
    pub fn set(self, renderer: impl Fn(&Shown<'_>) -> Option<String> + Send + Sync + 'static) -> Result<(), Status> {
        // The renderer lives until the plugin unloads; replacing it keeps
        // the old one, which the host may still be calling.
        let user: *mut BoxedRenderer = Box::into_raw(Box::new(Box::new(renderer)));
        let table = unsafe { &*self.table };
        // SAFETY: the trampoline matches the renderer's type and `user`
        // lives for as long as the plugin.
        status_result(unsafe { (table.set_renderer)(table.context, Some(render_trampoline), user.cast()) })
    }

    /// Removes this plugin's renderer.
    pub fn clear(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_renderer)(table.context, None, ptr::null_mut()) })
    }

    /// Asks again about every message shown, as the renderer's answers
    /// have changed.
    pub fn refresh(self) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.refresh)(table.context) })
    }
}

unsafe extern "C" fn render_trampoline(
    user: *mut c_void,
    channel: u64,
    message: u64,
    guild: u64,
    json: PcStr,
    sink: *const TextSinkV1,
) -> u8 {
    catch_boundary(|| {
        // SAFETY: `user` is the renderer `Render::set` registered; the text
        // and sink are lent for this call.
        let renderer = unsafe { &*user.cast::<BoxedRenderer>() };
        let Ok(json) = (unsafe { json.as_str() }) else { return RENDER_PASS };
        let Some(answer) = renderer(&Shown { channel, message, guild, json }) else { return RENDER_PASS };
        if sink.is_null() || answer.len() > MAX_RENDER_OUTPUT {
            return RENDER_PASS;
        }
        // SAFETY: the host's sink lives for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&answer)) };
        RENDER_CHANGE
    })
    .unwrap_or(RENDER_PASS)
}
