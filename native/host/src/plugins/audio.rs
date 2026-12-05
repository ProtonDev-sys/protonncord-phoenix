//! `protoncord.audio` for plugins: each call checks the plugin has the
//! interface and `discord: notifications`, then hands over to
//! `crate::sounds` or the desktop's Open dialog, which, as every window of
//! the host's a plugin opens, also needs `desktop: dialogs`.

use super::{PluginContext, generation::catch_host_status, pc_bytes, pc_str, plugin_context};
use crate::{desktop, sounds};
use protoncord_phoenix_api::{
    BytesSinkV1, CANCELLED, CONFLICT, DENIED, ERROR, INVALID_ARGUMENT, INVALID_STATE, MAX_SOUND_BYTES, OK, PcBytes,
    PcStr, Status, TextSinkV1, UNSUPPORTED,
};
use std::{ffi::c_void, sync::atomic::Ordering};

const CAPABILITY: &str = "audio";
const PERMISSION: &str = "discord:notifications";
/// The most Open dialogs one plugin may have open at once.
const MAX_DIALOGS: usize = 2;

/// The calling plugin's context, if it has this interface and permission.
fn enter<'a>(context: *mut c_void) -> Result<(&'a PluginContext, super::generation::InFlightGuard), Status> {
    // SAFETY: the interface table supplies its own context.
    let context = unsafe { plugin_context(context) }?;
    if !context.capabilities.contains(CAPABILITY) || !context.granted().scopes.holds(PERMISSION) {
        return Err(DENIED);
    }
    let guard = context.generation.try_enter().ok_or(INVALID_STATE)?;
    Ok((context, guard))
}

pub(super) unsafe extern "C" fn set_sound(context: *mut c_void, name: PcStr, bytes: PcBytes) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context) {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        let (Ok(name), Ok(bytes)) = (pc_str(name, "sound name"), pc_bytes(bytes)) else {
            return INVALID_ARGUMENT;
        };
        if crate::tweaks::status(sounds::TWEAK.title).is_err() {
            return UNSUPPORTED;
        }
        match sounds::set(context.generation.id(), name, bytes) {
            Ok(()) => OK,
            Err(sounds::Refused::Invalid) => INVALID_ARGUMENT,
            Err(sounds::Refused::Full) => {
                context.logger.line(&context.id, "WARN", "cannot replace a sound: this run keeps no more sound files");
                CONFLICT
            }
        }
    })
}

pub(super) unsafe extern "C" fn use_sound(context: *mut c_void, name: PcStr, other: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context) {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        let (Ok(name), Ok(other)) = (pc_str(name, "sound name"), pc_str(other, "other sound name")) else {
            return INVALID_ARGUMENT;
        };
        if crate::tweaks::status(sounds::TWEAK.title).is_err() {
            return UNSUPPORTED;
        }
        match sounds::alias(context.generation.id(), name, other) {
            Ok(()) => OK,
            Err(_) => INVALID_ARGUMENT,
        }
    })
}

pub(super) unsafe extern "C" fn choose_file(
    context: *mut c_void,
    name: *const TextSinkV1,
    bytes: *const BytesSinkV1,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context) {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        if name.is_null() || bytes.is_null() {
            return INVALID_ARGUMENT;
        }
        if !context.granted().scopes.allows_desktop("dialogs") {
            return DENIED;
        }
        // Counted with the plugin's other windows.
        let open = context.dialogs.fetch_add(1, Ordering::AcqRel);
        let _close = Closing(context);
        if open >= MAX_DIALOGS {
            return CONFLICT;
        }
        let generation = &context.generation;
        match desktop::open_sound(MAX_SOUND_BYTES as u64, &|| generation.is_active()) {
            Ok(chosen) => {
                // SAFETY: both sinks are the plugin's to write through for
                // this call.
                unsafe {
                    ((*name).write)((*name).context, PcStr::from_borrowed(&chosen.name));
                    ((*bytes).write)((*bytes).context, PcBytes::from_borrowed(&chosen.bytes));
                }
                OK
            }
            Err(desktop::NotChosen::Cancelled) => CANCELLED,
            Err(desktop::NotChosen::Invalid) => INVALID_ARGUMENT,
            Err(desktop::NotChosen::Failed(why)) => {
                context.logger.line(&context.id, "WARN", &format!("cannot read a sound file: {why}"));
                ERROR
            }
        }
    })
}

/// Counts the dialog as closed when dropped.
struct Closing<'a>(&'a PluginContext);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        self.0.dialogs.fetch_sub(1, Ordering::AcqRel);
    }
}
