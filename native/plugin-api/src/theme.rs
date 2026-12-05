//! `protoncord.theme`: the themes, and a plugin's own layer over the active
//! one.
//!
//! Phoenix draws with its own colours, then the active theme's, then each
//! plugin's layer, later plugins over earlier ones. A layer has the keys a
//! `theme.json` has for colours and fonts: `colors`, `saturation`, `panels`
//! and `fonts`. Every function needs the `discord: interface` permission.

use super::*;

pub const THEME_INTERFACE_NAME: &str = "protoncord.theme";
pub const THEME_INTERFACE_VERSION: u32 = 1;

/// Writes the themes and what Phoenix is drawn with as JSON:
/// `{"active": id or null, "themes": [{"id", "name", "description",
/// "usable"}], "saturation", "fonts": {"text", "code", "headings"}}`.
pub type ThemeReadFn = unsafe extern "C" fn(*mut c_void, *const TextSinkV1) -> Status;
/// Switches to the theme with this ID or name (ignoring case), or to
/// Discord's own colours for an empty one, and saves the choice as the
/// Themes page does. `NOT_FOUND` for no such theme, `INVALID_STATE` for one
/// that cannot be used.
pub type ThemeSelectFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;
/// The colour a token is drawn in now, `0xRRGGBBAA`, every layer applied.
/// `NOT_FOUND` for a token Phoenix does not have.
pub type ThemeColorFn = unsafe extern "C" fn(*mut c_void, PcStr, *mut u32) -> Status;
/// Replaces this plugin's layer with the JSON given; empty text removes it,
/// as does unloading. `INVALID_ARGUMENT` for JSON that is not a layer.
pub type ThemeSetLayerFn = unsafe extern "C" fn(*mut c_void, PcStr) -> Status;

#[repr(C)]
pub struct ThemeApiV1 {
    pub struct_size: u32,
    pub version: u32,
    pub context: *mut c_void,
    pub read: ThemeReadFn,
    pub select: ThemeSelectFn,
    pub color: ThemeColorFn,
    pub set_layer: ThemeSetLayerFn,
}

impl Host {
    pub fn theme(self) -> Result<Theme, Status> {
        let table = self.lookup::<ThemeApiV1>(THEME_INTERFACE_NAME, THEME_INTERFACE_VERSION)?;
        // SAFETY: lookup grants access to the size/version prefix. The rest is size-checked.
        let valid = unsafe {
            (*table).struct_size as usize >= size_of::<ThemeApiV1>()
                && (*table).version >= THEME_INTERFACE_VERSION
                && (&raw const (*table).read).cast::<Option<ThemeReadFn>>().read().is_some()
                && (&raw const (*table).select).cast::<Option<ThemeSelectFn>>().read().is_some()
                && (&raw const (*table).color).cast::<Option<ThemeColorFn>>().read().is_some()
                && (&raw const (*table).set_layer).cast::<Option<ThemeSetLayerFn>>().read().is_some()
        };
        valid.then_some(Theme { table }).ok_or(INCOMPATIBLE_ABI)
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    table: *const ThemeApiV1,
}

// SAFETY: the host owns the immutable table for the plugin's lifetime.
unsafe impl Send for Theme {}
unsafe impl Sync for Theme {}

impl Theme {
    /// The themes and what Phoenix is drawn with, as JSON.
    pub fn read(self) -> Result<String, Status> {
        let mut text = String::new();
        let sink = text_sink(&mut text);
        let table = unsafe { &*self.table };
        // SAFETY: the sink and the string it fills live for this call.
        status_result(unsafe { (table.read)(table.context, &raw const sink) })?;
        Ok(text)
    }

    /// Switches to the theme with this ID or name; empty for Discord's own
    /// colours.
    pub fn select(self, theme: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.select)(table.context, PcStr::from_borrowed(theme)) })
    }

    /// The colour `token` is drawn in now, `0xRRGGBBAA`.
    pub fn color(self, token: &str) -> Result<u32, Status> {
        let mut colour = 0;
        let table = unsafe { &*self.table };
        // SAFETY: the token and the output live for this call.
        status_result(unsafe { (table.color)(table.context, PcStr::from_borrowed(token), &mut colour) })?;
        Ok(colour)
    }

    /// Replaces this plugin's layer: JSON with `colors`, `saturation`,
    /// `panels` and `fonts` as in `theme.json`. Empty removes it.
    pub fn set_layer(self, layer: &str) -> Result<(), Status> {
        let table = unsafe { &*self.table };
        status_result(unsafe { (table.set_layer)(table.context, PcStr::from_borrowed(layer)) })
    }
}
