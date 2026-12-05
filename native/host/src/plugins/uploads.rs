//! `protoncord.uploads` for plugins: the hook given each file of a message
//! the user sends. Setting it needs `messages: rewrite`, as it changes what
//! the user sends, and `messages: files`.

use super::{
    extensions::permitted,
    generation::{catch_host_status, catch_plugin_status},
};
use crate::uploads;
use protoncord_phoenix_api::{
    BytesSinkV1, INVALID_STATE, OK, PcBytes, PcFileV1, PcStr, Status, TextSinkV1, UPLOAD_REPLACE, UploadHookFn,
};
use std::ffi::c_void;

const CAPABILITY: &str = "uploads";
const PERMISSIONS: &[&str] = &["messages:rewrite", "messages:files"];

unsafe extern "C" fn collect_text(context: *mut c_void, text: PcStr) {
    // SAFETY: `context` is the String below; the plugin lends `text` for
    // this call.
    let output = unsafe { &mut *context.cast::<String>() };
    if let Ok(text) = unsafe { text.as_str() } {
        output.push_str(text);
    }
}

unsafe extern "C" fn collect_bytes(context: *mut c_void, bytes: PcBytes) {
    // SAFETY: `context` is the Vec below; the plugin lends `bytes` for this
    // call.
    let output = unsafe { &mut *context.cast::<Vec<u8>>() };
    if let Ok(bytes) = unsafe { bytes.as_slice() } {
        // Past the largest file, the answer is refused anyway.
        if output.len() + bytes.len() <= protoncord_phoenix_api::MAX_UPLOAD_FILE + 1 {
            output.extend_from_slice(bytes);
        }
    }
}

pub(super) unsafe extern "C" fn set_hook(context: *mut c_void, hook: Option<UploadHookFn>, user: *mut c_void) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match permitted(context, CAPABILITY, PERMISSIONS) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let owner = context.generation.id();
        let Some(hook) = hook else {
            uploads::set_hook(owner, None);
            return OK;
        };
        let generation = context.generation.clone();
        let user = user as usize;
        let call: uploads::Hook = Box::new(move |account, channel, file| {
            // A draining or faulted plugin changes nothing.
            let _guard = generation.try_enter()?;
            let lent = PcFileV1 {
                name: PcStr::from_borrowed(file.name),
                mime: PcStr::from_borrowed(file.mime),
                data: PcBytes::from_borrowed(file.bytes),
                spoiler: u8::from(file.spoiler),
            };
            let (mut name, mut bytes) = (String::new(), Vec::new());
            let name_sink = TextSinkV1 { context: (&raw mut name).cast(), write: collect_text };
            let bytes_sink = BytesSinkV1 { context: (&raw mut bytes).cast(), write: collect_bytes };
            // SAFETY: the plugin registered `hook` with `user`; the file and
            // sinks outlive the call.
            let answer = catch_plugin_status(|| unsafe {
                i32::from(hook(user as *mut c_void, account, channel, &lent, &name_sink, &bytes_sink))
            });
            if answer != i32::from(UPLOAD_REPLACE) {
                return None;
            }
            // Nothing written to a sink leaves that part as it was.
            Some(uploads::Changed {
                name: (!name.is_empty()).then_some(name),
                bytes: (!bytes.is_empty()).then_some(bytes),
            })
        });
        uploads::set_hook(owner, Some(call));
        if !context.generation.is_active() {
            uploads::set_hook(owner, None);
            return INVALID_STATE;
        }
        OK
    })
}
