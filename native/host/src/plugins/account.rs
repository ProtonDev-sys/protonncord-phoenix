//! `protoncord.account` for plugins: what a plugin may read about the
//! signed-in account itself. Each call checks the plugin has the interface
//! and the permission, then asks Discord through the session `session.rs`
//! borrows from Phoenix. Nothing here changes the account or signs a
//! device out: the only request made is `GET /auth/sessions`.

use super::{generation::catch_host_status, plugin_context};
use crate::session;
use protoncord_phoenix_api::{DENIED, ERROR, INVALID_ARGUMENT, INVALID_STATE, OK, PcStr, Status, TextSinkV1};
use std::ffi::c_void;

const CAPABILITY: &str = "account";

/// The devices signed in to the account, as Discord's JSON.
fn sessions_json() -> Result<String, Status> {
    session::account().ok_or_else(session::absent)?;
    let answer = session::json("GET", "/auth/sessions", None).map_err(|why| {
        if why == crate::send::SESSION_UNAVAILABLE {
            return session::absent();
        }
        crate::log("account", "WARN", &format!("cannot read the account's sessions: {why}"));
        ERROR
    })?;
    let text = String::from_utf8(answer).map_err(|_| ERROR)?;
    // Only a JSON object is handed on.
    serde_json::from_str::<serde_json::Value>(&text).ok().filter(serde_json::Value::is_object).ok_or(ERROR)?;
    Ok(text)
}

pub(super) unsafe extern "C" fn sessions(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the interface table supplies its own context.
        let context = match unsafe { plugin_context(context) } {
            Ok(context) => context,
            Err(status) => return status,
        };
        if !context.capabilities.contains(CAPABILITY) || !context.granted().scopes.holds("account:sessions") {
            return DENIED;
        }
        let Some(_guard) = context.generation.try_enter() else { return INVALID_STATE };
        match sessions_json() {
            Ok(text) => {
                // SAFETY: checked non-null; the plugin keeps it alive for the call.
                let sink = unsafe { &*sink };
                unsafe { (sink.write)(sink.context, PcStr::from_borrowed(&text)) };
                OK
            }
            Err(status) => status,
        }
    })
}
