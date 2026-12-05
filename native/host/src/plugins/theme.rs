//! `protoncord.theme`: the themes, and each plugin's layer over the active
//! one. Every function needs `discord: interface`.

use super::{extensions::permitted, generation::catch_host_status, pc_str};
use crate::settings::{self, NotChosen};
use protoncord_phoenix_api::{
    INVALID_ARGUMENT, INVALID_STATE, NOT_FOUND, OK, PcStr, Status, TextSinkV1, ERROR,
};
use std::ffi::c_void;

const CAPABILITY: &str = "theme";
const NEEDS: &[&str] = &["discord:interface"];

/// Removes `owner`'s layer.
pub(super) fn revoke(owner: u64) {
    if crate::theme::set_layer(owner, crate::theme::Layer::default()) {
        settings::layers_changed();
    }
}

pub(super) unsafe extern "C" fn read(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (_, _guard) = match permitted(context, CAPABILITY, NEEDS) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let report = settings::theme_report();
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(&report)) };
        OK
    })
}

pub(super) unsafe extern "C" fn select(context: *mut c_void, theme: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, CAPABILITY, NEEDS) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Some(theme) = pc_str(theme, "theme").ok() else { return INVALID_ARGUMENT };
        match settings::choose_theme(theme) {
            Ok(()) if theme.trim().is_empty() => {
                crate::log("theme", "INFO", &format!("{} chose Discord's colours", context.id));
                OK
            }
            Ok(()) => {
                crate::log("theme", "INFO", &format!("{} chose the theme {}", context.id, theme.trim()));
                OK
            }
            Err(NotChosen::Missing) => NOT_FOUND,
            Err(NotChosen::Broken) => INVALID_STATE,
            Err(NotChosen::Failed(error)) => {
                crate::log("plugins", "WARN", &format!("could not choose a theme: {error}"));
                ERROR
            }
        }
    })
}

pub(super) unsafe extern "C" fn color(context: *mut c_void, token: PcStr, rgba: *mut u32) -> Status {
    catch_host_status(|| {
        let (_, _guard) = match permitted(context, CAPABILITY, NEEDS) {
            Ok(values) => values,
            Err(status) => return status,
        };
        if rgba.is_null() {
            return INVALID_ARGUMENT;
        }
        let Some(token) = pc_str(token, "token").ok() else { return INVALID_ARGUMENT };
        match settings::colour(token.trim()) {
            Some(colour) => {
                // SAFETY: checked above; the plugin lends it for this call.
                unsafe { rgba.write_unaligned(colour) };
                OK
            }
            None => NOT_FOUND,
        }
    })
}

pub(super) unsafe extern "C" fn set_layer(context: *mut c_void, layer: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, CAPABILITY, NEEDS) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Some(json) = pc_str(layer, "layer").ok() else { return INVALID_ARGUMENT };
        let layer = match crate::theme::Layer::parse(json) {
            Ok(layer) => layer,
            Err(error) => {
                crate::log("plugins", "WARN", &format!("{}: not a theme layer: {error}", context.id));
                return INVALID_ARGUMENT;
            }
        };
        let owner = context.generation.id();
        let empty = layer == crate::theme::Layer::default();
        if crate::theme::set_layer(owner, layer) {
            let what = if empty { "removed its theme layer" } else { "set its theme layer" };
            crate::log("theme", "INFO", &format!("{} {what}", context.id));
            settings::layers_changed();
        }
        // A plugin unloaded meanwhile keeps no layer.
        if !context.generation.is_active() {
            revoke(owner);
            return INVALID_STATE;
        }
        OK
    })
}
