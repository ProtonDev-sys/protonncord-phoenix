//! `protoncord.actions` for plugins: each call checks the plugin has the
//! interface and the permission, then hands over to `crate::actions`.

use super::{PluginContext, generation::catch_host_status, pc_str, plugin_context};
use crate::actions::{self, Error};
use protoncord_phoenix_api::{
    DENIED, ERROR, INVALID_ARGUMENT, INVALID_STATE, NOT_FOUND, OK, PcId, PcStr, Status, TextSinkV1,
};
use std::ffi::c_void;

const CAPABILITY: &str = "actions";

/// The calling plugin's context, if it has this interface and `permission`.
fn enter<'a>(
    context: *mut c_void,
    permission: &str,
) -> Result<(&'a PluginContext, super::generation::InFlightGuard), Status> {
    // SAFETY: the interface table supplies its own context.
    let context = unsafe { plugin_context(context) }?;
    if !context.capabilities.contains(CAPABILITY) || !context.granted().scopes.holds(permission) {
        return Err(DENIED);
    }
    let guard = context.generation.try_enter().ok_or(INVALID_STATE)?;
    Ok((context, guard))
}

/// The status for an action that was not done, logged when Discord or
/// Spotify refused. Nothing the request carried is logged.
fn status(context: &PluginContext, what: &str, error: Error) -> Status {
    match error {
        Error::Session => crate::session::absent(),
        Error::Denied => DENIED,
        Error::Invalid => INVALID_ARGUMENT,
        Error::NotFound => NOT_FOUND,
        Error::Unlinked => INVALID_STATE,
        Error::Failed(why) => {
            context.logger.line("actions", "WARN", &format!("cannot {what}: {why}"));
            ERROR
        }
    }
}

fn write_text(sink: *const TextSinkV1, text: &str) {
    // SAFETY: callers check the sink is non-null; the plugin keeps it alive
    // for the call.
    let sink = unsafe { &*sink };
    unsafe { (sink.write)(sink.context, PcStr::from_borrowed(text)) };
}

/// Answers with text or a status.
fn answer(context: &PluginContext, what: &str, result: Result<String, Error>, sink: *const TextSinkV1) -> Status {
    match result {
        Ok(text) => {
            write_text(sink, &text);
            OK
        }
        Err(error) => status(context, what, error),
    }
}

pub(super) unsafe extern "C" fn post(
    context: *mut c_void,
    channel: PcId,
    text: PcStr,
    reply_to: PcId,
    flags: u32,
    message: *mut PcId,
) -> Status {
    catch_host_status(|| {
        if message.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, "messages:send") {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        let Ok(text) = pc_str(text, "message text") else { return INVALID_ARGUMENT };
        match actions::post(channel, text, reply_to, flags) {
            Ok(id) => {
                // SAFETY: checked non-null above.
                unsafe { *message = id };
                OK
            }
            Err(error) => status(context, "post a message", error),
        }
    })
}

pub(super) unsafe extern "C" fn pin(
    context: *mut c_void,
    channel: PcId,
    message: PcId,
    action: u32,
    pinned: *mut u8,
) -> Status {
    catch_host_status(|| {
        if pinned.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, "messages:manage") {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        match actions::pin(channel, message, action) {
            Ok(now) => {
                // SAFETY: checked non-null above.
                unsafe { *pinned = u8::from(now) };
                OK
            }
            Err(error) => status(context, "pin a message", error),
        }
    })
}

pub(super) unsafe extern "C" fn members(context: *mut c_void, channel: PcId, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, "account:conversations") {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        answer(context, "read a conversation's members", actions::members(channel), sink)
    })
}

pub(super) unsafe extern "C" fn friend_invites(
    context: *mut c_void,
    action: u32,
    code: PcStr,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, "account:friends") {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        let Ok(code) = pc_str(code, "invite code") else { return INVALID_ARGUMENT };
        answer(context, "use friend invites", actions::friend_invites(action, code), sink)
    })
}

pub(super) unsafe extern "C" fn request(
    context: *mut c_void,
    method: PcStr,
    path: PcStr,
    body: PcStr,
    http_status: *mut u32,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        if http_status.is_null() || sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, "api:any") {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        let (Ok(method), Ok(path), Ok(body)) =
            (pc_str(method, "request method"), pc_str(path, "request path"), pc_str(body, "request body"))
        else {
            return INVALID_ARGUMENT;
        };
        match actions::request(method, path, (!body.is_empty()).then_some(body)) {
            Ok((answered, text)) => {
                // SAFETY: checked non-null above.
                unsafe { *http_status = answered };
                write_text(sink, &text);
                OK
            }
            Err(error) => status(context, "make a request", error),
        }
    })
}

pub(super) unsafe extern "C" fn now_playing(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, "account:activity") {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        answer(context, "read what Spotify is playing", actions::now_playing(), sink)
    })
}
