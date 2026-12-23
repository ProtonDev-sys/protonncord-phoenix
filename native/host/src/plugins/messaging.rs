//! Messaging v2 retains the v1 table layout. User-initiated sends carry their
//! own context. Independent requests (account, DM metadata, history, posts
//! and uploads) use the signed-in session `crate::session` borrows from
//! Phoenix, and reach only DMs and group DMs.

use super::{PluginContext, generation::catch_host_status, pc_str, plugin_context};
use crate::{
    policy, send,
    session::{self, GROUP_DM},
};
use protoncord_phoenix_api::{
    BUFFER_TOO_SMALL, BytesSinkV1, CANCELLED, CONFLICT, DENIED, DecryptFn, ERROR, EditFn,
    EncryptFn, ForwardFn, INVALID_ARGUMENT, INVALID_STATE, NOT_FOUND, OK, PcBytes, PcFileV1, PcStr, ProjectFn, SealEditFn, SealFilesFn, Status, TIMEOUT,
    NotificationPreviewFn, TextSinkV1, UNSUPPORTED,
};
use protonncord_pcem::upload;
use std::ffi::c_void;
use zeroize::Zeroizing;

const CAPABILITY: &str = "messaging";

/// The calling plugin's context, if it has this interface and every one of
/// the permissions in `needs`, each written as `grants::Scopes::holds`
/// takes them.
fn enter<'a>(
    context: *mut c_void,
    needs: &[&str],
) -> Result<(&'a PluginContext, super::generation::InFlightGuard), Status> {
    // SAFETY: the interface table supplies its own context.
    let context = unsafe { plugin_context(context) }?;
    if !context.capabilities.contains(CAPABILITY) || !needs.iter().all(|permission| context.granted().scopes.holds(permission)) {
        return Err(DENIED);
    }
    let guard = context.generation.try_enter().ok_or(INVALID_STATE)?;
    Ok((context, guard))
}

pub(super) unsafe extern "C" fn account(context: *mut c_void, output: *mut u64) -> Status {
    catch_host_status(|| {
        if output.is_null() {
            return INVALID_ARGUMENT;
        }
        if let Err(status) = enter(context, &["account:identity"]) {
            return status;
        }
        match send::account() {
            Some(account) => {
                // SAFETY: checked non-null above.
                unsafe { *output = account };
                OK
            }
            // Phoenix has not made a signed-in request yet.
            None => session::absent(),
        }
    })
}

/// Logs a failed session call, without anything it carried.
fn failed(context: &PluginContext, what: &str, channel: u64, error: &str) -> Status {
    if error == send::SESSION_UNAVAILABLE {
        return session::absent();
    }
    context.logger.line(
        "messaging",
        "WARN",
        &format!("cannot {what} conversation {channel}: {error}"),
    );
    ERROR
}

fn write_text(sink: *const TextSinkV1, text: &str) {
    // SAFETY: callers check the sink is non-null; the plugin keeps it alive
    // for the call.
    let sink = unsafe { &*sink };
    unsafe { (sink.write)(sink.context, PcStr::from_borrowed(text)) };
}

pub(super) unsafe extern "C" fn recipients(
    context: *mut c_void,
    channel: u64,
    group: *mut u8,
    ids: *mut u64,
    capacity: usize,
    required: *mut usize,
) -> Status {
    members(context, None, channel, group, ids, capacity, required)
}

pub(super) unsafe extern "C" fn recipients_as(
    context: *mut c_void,
    account: u64,
    channel: u64,
    group: *mut u8,
    ids: *mut u64,
    capacity: usize,
    required: *mut usize,
) -> Status {
    members(context, Some(account), channel, group, ids, capacity, required)
}

/// The other members of `channel` as `account`, or the account it is asked
/// about as, sees them.
fn members(
    context: *mut c_void,
    account: Option<u64>,
    channel: u64,
    group: *mut u8,
    ids: *mut u64,
    capacity: usize,
    required: *mut usize,
) -> Status {
    catch_host_status(|| {
        if group.is_null() || required.is_null() || (ids.is_null() && capacity != 0) {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, &["account:conversations"]) {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        // Discord lists the other members; the account asking is not one.
        let (kind, members) = match session::members(account, channel) {
            Ok(found) => found,
            Err(error) => return failed(context, "read the members of", channel, &error),
        };
        // SAFETY: the output pointers were checked above, and `ids` holds
        // `capacity` entries.
        unsafe {
            *group = u8::from(kind == GROUP_DM);
            *required = members.len();
            if members.len() > capacity {
                return BUFFER_TOO_SMALL;
            }
            std::ptr::copy_nonoverlapping(members.as_ptr(), ids, members.len());
        }
        OK
    })
}

pub(super) unsafe extern "C" fn set_protected(
    context: *mut c_void,
    account: u64,
    channel: u64,
    protected: u8,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:rewrite"]) else {
            return DENIED;
        };
        match policy::set(account, channel, protected != 0) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                ERROR
            }
        }
    })
}

pub(super) unsafe extern "C" fn is_protected(
    context: *mut c_void,
    account: u64,
    channel: u64,
    output: *mut u8,
) -> Status {
    catch_host_status(|| {
        if output.is_null() {
            return INVALID_ARGUMENT;
        }
        let Ok((_context, _guard)) = enter(context, &["messages:rewrite"]) else {
            return DENIED;
        };
        // SAFETY: checked non-null above.
        unsafe { *output = policy::is_protected(account, channel) as u8 };
        OK
    })
}

/// A plugin's encryptor and its argument, called from Phoenix's send path.
struct Encryptor {
    function: EncryptFn,
    user: usize,
}

unsafe extern "C" fn write_sink(context: *mut c_void, text: PcStr) {
    // SAFETY: `context` is the `String` the host passed with this sink.
    let output = unsafe { &mut *context.cast::<String>() };
    // SAFETY: the plugin keeps `text` alive for this call.
    if let Ok(text) = unsafe { text.as_str() } {
        output.push_str(text);
    }
}

pub(super) unsafe extern "C" fn set_encryptor(
    context: *mut c_void,
    function: Option<EncryptFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:rewrite"]) else {
            return DENIED;
        };
        let generation = context.generation.clone();
        let Some(function) = function else {
            send::revoke_generation(generation.id());
            return OK;
        };
        // Only the send guard asks an encryptor, and it is what keeps
        // plaintext out of a protected conversation. A build without it
        // must not let the plugin believe its messages are encrypted, so
        // this refuses rather than waits.
        if let Err(why) = crate::startup::site_status(crate::startup::SiteKind::SendGuard) {
            context.logger.line("messaging", "ERROR", &format!("cannot encrypt messages on this Discord build: {why}"));
            return UNSUPPORTED;
        }
        let encryptor = Encryptor {
            function,
            user: user as usize,
        };
        let prepare: send::Prepare = Box::new(move |account, channel, text, sink| {
            // A draining or faulted plugin encrypts nothing: the message is
            // refused instead.
            let Some(_guard) = generation.try_enter() else {
                return false;
            };
            let mut output = String::new();
            let host_sink = TextSinkV1 {
                context: (&raw mut output).cast(),
                write: write_sink,
            };
            // SAFETY: the plugin registered `function` with `user`; the text
            // and sink outlive the call.
            let wrote = unsafe {
                (encryptor.function)(
                    encryptor.user as *mut c_void,
                    account,
                    channel,
                    PcStr::from_borrowed(text),
                    &host_sink,
                )
            };
            if wrote == 1 {
                sink(&output);
            }
            wrote == 1
        });
        match send::set_preparer(context.generation.id(), prepare) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                UNSUPPORTED
            }
        }
    })
}

pub(super) unsafe extern "C" fn set_editor(
    context: *mut c_void,
    open: Option<EditFn>,
    seal: Option<EditFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:read", "messages:rewrite"]) else {
            return DENIED;
        };
        let Some(seal) = seal else {
            send::clear_editor(context.generation.id());
            return OK;
        };
        let user = user as usize;
        // One of the plugin's hooks for edits, called when Phoenix opens a
        // message's editor or sends an edit.
        let hook = |function: EditFn| -> send::Edit {
            let generation = context.generation.clone();
            Box::new(move |account, channel, message, text, sink| {
                // A draining or faulted plugin answers nothing: the editor
                // keeps the envelope, and the edit is refused.
                let Some(_guard) = generation.try_enter() else {
                    return false;
                };
                let mut output = String::new();
                let host_sink = TextSinkV1 {
                    context: (&raw mut output).cast(),
                    write: write_sink,
                };
                // SAFETY: the plugin registered `function` with `user`; the
                // text and sink outlive the call.
                let wrote = unsafe {
                    function(
                        user as *mut c_void,
                        account,
                        channel,
                        message,
                        PcStr::from_borrowed(text),
                        &host_sink,
                    )
                };
                if wrote == 1 {
                    sink(&output);
                }
                wrote == 1
            })
        };
        let editor = send::Editor {
            open: open.map(hook),
            seal: hook(seal),
        };
        match send::set_editor(context.generation.id(), editor) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                UNSUPPORTED
            }
        }
    })
}

struct InlineDecryptor {
    function: DecryptFn,
    user: usize,
}

pub(super) unsafe extern "C" fn set_decryptor(
    context: *mut c_void,
    function: Option<DecryptFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:read", "messages:display"]) else {
            return DENIED;
        };
        let generation = context.generation.clone();
        let Some(function) = function else {
            crate::reveal::revoke_generation(generation.id());
            return OK;
        };
        let decryptor = InlineDecryptor {
            function,
            user: user as usize,
        };
        let handler: crate::reveal::DecryptHandler = Box::new(move |channel_hint, envelope| {
            let Some(_guard) = generation.try_enter() else {
                return None;
            };
            let mut output = String::new();
            let host_sink = TextSinkV1 {
                context: (&raw mut output).cast(),
                write: write_sink,
            };
            // SAFETY: plugin registered `function` with `user`; `envelope` & `sink` outlive call.
            let wrote = unsafe {
                (decryptor.function)(
                    decryptor.user as *mut c_void,
                    channel_hint,
                    PcStr::from_borrowed(envelope),
                    &host_sink,
                )
            };
            (wrote == 1).then_some(output)
        });
        match crate::reveal::set_decryptor(
            context.generation.id(),
            || context.generation.is_active(),
            handler,
        ) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                UNSUPPORTED
            }
        }
    })
}

pub(super) unsafe extern "C" fn channel_info(
    context: *mut c_void,
    channel: u64,
    sink: *const TextSinkV1,
) -> Status {
    describe(context, None, channel, sink)
}

pub(super) unsafe extern "C" fn channel_info_as(
    context: *mut c_void,
    account: u64,
    channel: u64,
    sink: *const TextSinkV1,
) -> Status {
    describe(context, Some(account), channel, sink)
}

/// Writes the channel object `account`, or the account it is asked about
/// as, is given.
fn describe(context: *mut c_void, account: Option<u64>, channel: u64, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, &["account:conversations"]) {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        match session::dm_channel(account, channel) {
            Ok((_, value)) => {
                write_text(sink, &value.to_string());
                OK
            }
            Err(error) => failed(context, "read", channel, &error),
        }
    })
}

pub(super) unsafe extern "C" fn attachments(
    context: *mut c_void,
    channel: u64,
    message: u64,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        if let Err(status) = enter(context, &["messages:read"]) {
            return status;
        }
        match crate::projection::attached(channel, message) {
            Some(listed) => {
                write_text(sink, &listed);
                OK
            }
            None => NOT_FOUND,
        }
    })
}

pub(super) unsafe extern "C" fn fetch(
    context: *mut c_void,
    channel: u64,
    after: u64,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (context, _guard) = match enter(context, &["messages:read"]) {
            Ok(entered) => entered,
            Err(status) => return status,
        };
        match session::is_dm(None, channel) {
            Ok(true) => {}
            Ok(false) => return DENIED,
            Err(error) => return failed(context, "read", channel, &error),
        }
        let mut path = format!("/channels/{channel}/messages?limit=50");
        if after != 0 {
            path.push_str(&format!("&after={after}"));
        }
        let page = session::json("GET", &path, None)
            .and_then(|body| String::from_utf8(body).map_err(|_| "history is not UTF-8".into()));
        match page {
            Ok(page) => {
                write_text(sink, &page);
                OK
            }
            Err(error) => failed(context, "read the history of", channel, &error),
        }
    })
}

pub(super) unsafe extern "C" fn reveal(
    context: *mut c_void,
    envelope: PcStr,
    plaintext: PcStr,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:display"]) else {
            return DENIED;
        };
        let (Ok(envelope), Ok(plaintext)) =
            (pc_str(envelope, "envelope"), pc_str(plaintext, "plaintext"))
        else {
            return INVALID_ARGUMENT;
        };
        if !send::looks_encrypted(envelope) {
            return INVALID_ARGUMENT;
        }
        crate::reveal::add(
            context.generation.id(),
            || context.generation.is_active(),
            envelope,
            plaintext,
        );
        OK
    })
}

pub(super) unsafe extern "C" fn post(context: *mut c_void, channel: u64, text: PcStr) -> Status {
    post_text(context, None, channel, text)
}

pub(super) unsafe extern "C" fn post_as(context: *mut c_void, account: u64, channel: u64, text: PcStr) -> Status {
    post_text(context, Some(account), channel, text)
}

/// Posts ciphertext as `account`, or as the account `channel` is asked
/// about as.
fn post_text(context: *mut c_void, account: Option<u64>, channel: u64, text: PcStr) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:send"]) else {
            return DENIED;
        };
        let Ok(text) = pc_str(text, "message text") else {
            return INVALID_ARGUMENT;
        };
        // Only Secure Messaging envelopes and key announcements, so a
        // plugin can never post plaintext as the user.
        if !send::looks_encrypted(text) {
            return DENIED;
        }
        match session::is_dm(account, channel) {
            Ok(true) => {}
            Ok(false) => return DENIED,
            Err(error) => return failed(context, "post to", channel, &error),
        }
        let body = serde_json::json!({
            "content": text,
            "nonce": session::nonce().to_string(),
            "tts": false,
            "flags": 0,
        })
        .to_string();
        match session::json_as(account, "POST", &format!("/channels/{channel}/messages"), Some(&body)) {
            Ok(_) => OK,
            Err(error) => failed(context, "post to", channel, &error),
        }
    })
}

/// Largest encrypted upload: one attachment bundle.
const MAX_UPLOAD: usize = protonncord_pcem::attachment::LIMIT;
/// How long one upload may take from reservation to commit.
const UPLOAD_DEADLINE_MS: u64 = 5 * 60 * 1000;
/// Discord's upload slots stay valid for longer than this.
const SLOT_LIFETIME_MS: u64 = 10 * 60 * 1000;

/// Posts one encrypted attachment with its PCEM envelope: Discord reserves
/// an upload slot, the ciphertext is PUT there without credentials, and the
/// message is committed. `text` must be the sender's PCEM envelope for this
/// conversation and `filename` the bundle's opaque transport name.
pub(super) unsafe extern "C" fn post_file(
    context: *mut c_void,
    channel: u64,
    text: PcStr,
    filename: PcStr,
    data: PcBytes,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:send", "messages:files"]) else {
            return DENIED;
        };
        let (Ok(text), Ok(filename)) = (pc_str(text, "message text"), pc_str(filename, "filename"))
        else {
            return INVALID_ARGUMENT;
        };
        if data.length == 0 || data.length > MAX_UPLOAD {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the plugin keeps the borrowed buffer alive for this call.
        let Ok(data) = (unsafe { data.as_slice() }) else {
            return INVALID_ARGUMENT;
        };
        let Some(bundle) = filename
            .strip_prefix("pc-")
            .and_then(|rest| rest.strip_suffix("-0.pcaf"))
            .and_then(|id| protonncord_pcem::decode_fixed::<16>(id).ok())
        else {
            return INVALID_ARGUMENT;
        };
        let Some(account) = send::sender(channel) else {
            return session::absent();
        };
        match session::is_dm(None, channel) {
            Ok(true) => {}
            Ok(false) => return DENIED,
            Err(error) => return failed(context, "upload to", channel, &error),
        }
        let operation = match upload::Operation::new(
            upload::Context {
                account: account.to_string(),
                generation: context.generation.id(),
                channel: channel.to_string(),
            },
            text.to_owned(),
            data.to_vec(),
            bundle,
            session::nonce(),
        ) {
            // The envelope must be this account's PCEM for this conversation.
            Ok(operation) if operation.filename() == filename => operation,
            _ => return INVALID_ARGUMENT,
        };
        let active = || context.generation.is_active();
        // `execute` borrows its policy and transports separately.
        let transport = || Upload {
            account,
            channel,
            active: &active,
        };
        let deadline = protonncord_pcem::now() + UPLOAD_DEADLINE_MS;
        let result = upload::execute(
            operation,
            deadline,
            &mut transport(),
            &mut transport(),
            &mut transport(),
        );
        match result {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line(
                    "messaging",
                    "WARN",
                    &format!("encrypted upload to conversation {channel} failed: {error:?}"),
                );
                match error {
                    upload::Error::Cancelled => CANCELLED,
                    upload::Error::ContextChanged => CONFLICT,
                    upload::Error::Expired => TIMEOUT,
                    upload::Error::InvalidInput => INVALID_ARGUMENT,
                    _ => ERROR,
                }
            }
        }
    })
}

/// The live transports for `upload::execute`.
struct Upload<'a> {
    account: u64,
    channel: u64,
    active: &'a dyn Fn() -> bool,
}

impl upload::Policy for Upload<'_> {
    fn revalidate(&mut self, _: &upload::Operation, _: upload::Stage) -> Result<u64, upload::Error> {
        if !(self.active)() {
            return Err(upload::Error::Cancelled);
        }
        if send::sender(self.channel) != Some(self.account) {
            return Err(upload::Error::ContextChanged);
        }
        Ok(protonncord_pcem::now())
    }

    fn permits(&self, _: &upload::Operation, reservation: &upload::Reservation) -> bool {
        crate::net::upload_target(&reservation.url).is_ok()
    }
}

fn stage_error(status: u32) -> upload::Error {
    if status == 429 {
        upload::Error::RateLimited
    } else {
        upload::Error::Failed
    }
}

impl upload::Authenticated for Upload<'_> {
    fn reserve<'a>(
        &mut self,
        permit: upload::Reserve<'a>,
    ) -> Result<upload::Reservation<'a>, upload::Error> {
        let operation = permit.operation();
        let body = serde_json::json!({
            "files": [{"filename": operation.filename(), "file_size": operation.size(), "id": "0"}],
        })
        .to_string();
        let (status, response) = session::api(
            "POST",
            &format!("/channels/{}/attachments", self.channel),
            Some(&body),
        )
        .map_err(|_| upload::Error::Failed)?;
        if !(200..300).contains(&status) {
            return Err(stage_error(status));
        }
        let value: serde_json::Value =
            serde_json::from_slice(&response).map_err(|_| upload::Error::InvalidReservation)?;
        let slot = &value["attachments"][0];
        let (Some(url), Some(uploaded)) = (slot["upload_url"].as_str(), slot["upload_filename"].as_str())
        else {
            return Err(upload::Error::InvalidReservation);
        };
        Ok(permit.bind(
            Zeroizing::new(url.to_owned()),
            Zeroizing::new(uploaded.to_owned()),
            protonncord_pcem::now() + SLOT_LIFETIME_MS,
        ))
    }

    fn commit(&mut self, permit: upload::Commit<'_>) -> Result<(), upload::Error> {
        let operation = permit.operation();
        let body = serde_json::json!({
            "content": operation.envelope(),
            "nonce": operation.nonce().to_string(),
            "attachments": [{
                "id": "0",
                "filename": operation.filename(),
                "uploaded_filename": permit.uploaded_filename(),
            }],
        })
        .to_string();
        match session::api("POST", &format!("/channels/{}/messages", self.channel), Some(&body)) {
            Ok((status, _)) if (200..300).contains(&status) => Ok(()),
            Ok((status, _)) => Err(stage_error(status)),
            // The request may have reached Discord.
            Err(_) => Err(upload::Error::AmbiguousCommit),
        }
    }
}

impl upload::CredentialFree for Upload<'_> {
    fn put(&mut self, permit: upload::Put<'_>) -> Result<u16, upload::Error> {
        crate::net::upload_put(permit.url(), permit.bytes(), &|| true)
            .map(|status| status.min(u32::from(u16::MAX)) as u16)
            .map_err(|_| upload::Error::Failed)
    }
}

pub(super) unsafe extern "C" fn download_attachment(
    context: *mut c_void,
    channel: u64,
    attachment_id: u64,
    url: PcStr,
    max_bytes: usize,
    sink: *const BytesSinkV1,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let Ok((context, _guard)) = enter(context, &["messages:read", "messages:files"]) else {
            return DENIED;
        };
        let Ok(url) = pc_str(url, "attachment url") else {
            return INVALID_ARGUMENT;
        };
        match send::download_attachment(channel, attachment_id, url, max_bytes) {
            Ok(bytes) => {
                // SAFETY: checked non-null; the plugin keeps the sink alive for this call.
                let sink = unsafe { &*sink };
                unsafe { (sink.write)(sink.context, PcBytes::from_borrowed(&bytes)) };
                OK
            }
            Err(error) => {
                context.logger.line(
                    "messaging",
                    "WARN",
                    &format!("cannot download attachment {attachment_id} in conversation {channel}: {error}"),
                );
                ERROR
            }
        }
    })
}

struct MessageProjector {
    function: ProjectFn,
    user: usize,
}

pub(super) unsafe extern "C" fn set_projector(
    context: *mut c_void,
    function: Option<ProjectFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, &["messages:read", "messages:display"]) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let generation = context.generation.clone();
        let Some(function) = function else {
            crate::projection::revoke_generation(generation.id());
            return OK;
        };
        // The markdown label and translation hooks can work without the
        // message renderer. In that case no row could call this projector.
        if !crate::projection::available() {
            let why = crate::startup::site_status(crate::startup::SiteKind::Render)
                .err()
                .unwrap_or_else(|| "message rows are not hooked".to_owned());
            context.runs_without("message rows", &why);
            return UNSUPPORTED;
        }
        let projector = MessageProjector {
            function,
            user: user as usize,
        };
        let handler: crate::projection::ProjectHandler =
            Box::new(move |channel, message, author, envelope| {
                let Some(_guard) = generation.try_enter() else {
                    return None;
                };
                let mut output = String::new();
                let host_sink = TextSinkV1 {
                    context: (&raw mut output).cast(),
                    write: write_sink,
                };
                let wrote = unsafe {
                    (projector.function)(
                        projector.user as *mut c_void,
                        channel,
                        message,
                        author,
                        PcStr::from_borrowed(envelope),
                        &host_sink,
                    )
                };
                (wrote == 1).then_some(output)
            });
        match crate::projection::set_projector(
            context.generation.id(),
            &context.id,
            || context.generation.is_active(),
            handler,
        ) {
            Ok(()) => OK,
            Err(refused) => {
                context.logger.line("messaging", "ERROR", &refused.to_string());
                // Neither is about this Discord build, which `UNSUPPORTED` says.
                match refused {
                    crate::projection::Refused::Stopping => INVALID_STATE,
                    crate::projection::Refused::Taken => CONFLICT,
                }
            }
        }
    })
}

pub(super) unsafe extern "C" fn set_notification_preview(
    context: *mut c_void,
    function: Option<NotificationPreviewFn>,
    user: *mut c_void,
) -> Status {
    use crate::projection::preview;
    catch_host_status(|| {
        let needs = ["messages:read", "messages:display", "account:identity", "discord:notifications"];
        let (context, _guard) = match enter(context, &needs) {
            Ok(values) => values,
            Err(status) => return status,
        };
        let generation = context.generation.clone();
        let Some(function) = function else {
            return preview::set(generation.id(), None);
        };
        let user = user as usize;
        let handler: preview::Handler = std::sync::Arc::new(move |account, channel, message, author, envelope| {
            let _guard = generation.try_enter()?;
            let mut output = Zeroizing::new(String::new());
            let sink = TextSinkV1 {
                context: (&raw mut *output).cast(),
                write: write_sink,
            };
            // SAFETY: the generation guard keeps the callback and its
            // context alive. The borrowed envelope and sink last for this call.
            let wrote = unsafe {
                function(user as *mut c_void, account, channel, message, author, PcStr::from_borrowed(envelope), &sink)
            };
            (wrote == 1 && generation.is_active()).then_some(output)
        });
        preview::set(context.generation.id(), Some((handler, &context.granted().name)))
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn serve_media(
    context: *mut c_void,
    channel: u64,
    message: u64,
    index: usize,
    name: PcStr,
    mime: PcStr,
    data: PcBytes,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let Ok((context, _guard)) = enter(context, &["messages:files", "messages:display"]) else {
            return DENIED;
        };
        let (Ok(name), Ok(mime)) = (pc_str(name, "name"), pc_str(mime, "mime")) else {
            return INVALID_ARGUMENT;
        };
        if data.length == 0 || data.length > MAX_UPLOAD {
            return INVALID_ARGUMENT;
        }
        let Ok(bytes) = (unsafe { data.as_slice() }) else {
            return INVALID_ARGUMENT;
        };
        match crate::media::register(
            context.generation.id(),
            channel,
            message,
            index,
            name,
            mime,
            bytes.to_vec(),
        ) {
            Ok(url) => {
                write_text(sink, &url);
                OK
            }
            Err(error) => {
                context.logger.line("messaging", "WARN", error);
                ERROR
            }
        }
    })
}

struct FileSealer {
    function: SealFilesFn,
    user: usize,
}

unsafe extern "C" fn collect_text(context: *mut c_void, text: PcStr) {
    // SAFETY: `context` is the Vec below; the plugin keeps `text` alive for
    // this call.
    let parts = unsafe { &mut *context.cast::<Vec<String>>() };
    if let Ok(text) = unsafe { text.as_str() } {
        parts.push(text.to_owned());
    }
}

unsafe extern "C" fn collect_bytes(context: *mut c_void, bytes: PcBytes) {
    // SAFETY: `context` is the Vec below; the plugin keeps `bytes` alive for
    // this call.
    let parts = unsafe { &mut *context.cast::<Vec<Vec<u8>>>() };
    if let Ok(bytes) = unsafe { bytes.as_slice() } {
        parts.push(bytes.to_vec());
    }
}

pub(super) unsafe extern "C" fn set_file_sealer(
    context: *mut c_void,
    function: Option<SealFilesFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:rewrite", "messages:files"]) else {
            return DENIED;
        };
        let generation = context.generation.clone();
        let Some(function) = function else {
            // Only the sealer goes: the plugin still encrypts text.
            send::clear_sealer(generation.id());
            return OK;
        };
        let sealer = FileSealer {
            function,
            user: user as usize,
        };
        let seal: send::SealFiles = Box::new(move |account, channel, text, files| {
            let _guard = generation.try_enter()?;
            // How many files it may write is checked where they are used.
            let (envelope, files) = sealed_by(files, |raw, names, bytes| {
                // SAFETY: the plugin registered `function` with `user`; the
                // text, files and sinks outlive the call.
                unsafe {
                    (sealer.function)(
                        sealer.user as *mut c_void,
                        account,
                        channel,
                        PcStr::from_borrowed(text),
                        raw.as_ptr(),
                        raw.len(),
                        names,
                        bytes,
                    )
                }
            })?;
            Some(send::Sealed { envelope, files })
        });
        match send::set_sealer(context.generation.id(), seal) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                UNSUPPORTED
            }
        }
    })
}

/// What a plugin's sealing call writes: a first text, then each encrypted
/// file's name and bytes. `call` is given the files as the plugin takes
/// them, and both sinks.
fn sealed_by(
    files: &[send::File],
    call: impl FnOnce(&[PcFileV1], &TextSinkV1, &BytesSinkV1) -> u8,
) -> Option<(String, Vec<(String, Vec<u8>)>)> {
    let raw: Vec<PcFileV1> = files
        .iter()
        .map(|file| PcFileV1 {
            name: PcStr::from_borrowed(file.name),
            mime: PcStr::from_borrowed(file.mime),
            data: PcBytes::from_borrowed(file.data),
            spoiler: u8::from(file.spoiler),
        })
        .collect();
    let (mut texts, mut blobs) = (Vec::<String>::new(), Vec::<Vec<u8>>::new());
    let names = TextSinkV1 {
        context: (&raw mut texts).cast(),
        write: collect_text,
    };
    let bytes = BytesSinkV1 {
        context: (&raw mut blobs).cast(),
        write: collect_bytes,
    };
    let sealed = call(&raw, &names, &bytes);
    let mut texts = texts.into_iter();
    let first = texts.next()?;
    let names: Vec<String> = texts.collect();
    (sealed == 1 && names.len() == blobs.len()).then(|| (first, names.into_iter().zip(blobs).collect()))
}

pub(super) unsafe extern "C" fn set_file_preparer(
    context: *mut c_void,
    prepare: Option<SealFilesFn>,
    finish: Option<EditFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:rewrite", "messages:files"]) else {
            return DENIED;
        };
        let (prepare, finish) = match (prepare, finish) {
            (Some(prepare), Some(finish)) => (prepare, finish),
            (None, None) => {
                send::clear_file_preparer(context.generation.id());
                return OK;
            }
            _ => return INVALID_ARGUMENT,
        };
        let user = user as usize;
        let (preparing, finishing) = (context.generation.clone(), context.generation.clone());
        let preparer = send::FilePreparer {
            prepare: Box::new(move |account, channel, files| {
                let _guard = preparing.try_enter()?;
                let (number, files) = sealed_by(files, |raw, names, bytes| {
                    // SAFETY: the plugin registered `prepare` with `user`; the
                    // files and sinks outlive the call.
                    unsafe {
                        prepare(
                            user as *mut c_void,
                            account,
                            channel,
                            PcStr::from_borrowed(""),
                            raw.as_ptr(),
                            raw.len(),
                            names,
                            bytes,
                        )
                    }
                })?;
                Some(send::Prepared { number: number.parse().ok()?, files })
            }),
            finish: Box::new(move |account, channel, number, text, sink| {
                let Some(_guard) = finishing.try_enter() else {
                    return false;
                };
                let mut output = String::new();
                let host_sink = TextSinkV1 {
                    context: (&raw mut output).cast(),
                    write: write_sink,
                };
                // SAFETY: the plugin registered `finish` with `user`; the
                // text and sink outlive the call.
                let wrote = unsafe {
                    finish(user as *mut c_void, account, channel, number, PcStr::from_borrowed(text), &host_sink)
                };
                if wrote == 1 {
                    sink(&output);
                }
                wrote == 1
            }),
        };
        match send::set_file_preparer(context.generation.id(), preparer) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                UNSUPPORTED
            }
        }
    })
}

struct Forwarder {
    function: ForwardFn,
    user: usize,
}

pub(super) unsafe extern "C" fn set_forwarder(
    context: *mut c_void,
    function: Option<ForwardFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:read", "messages:rewrite", "messages:files"]) else {
            return DENIED;
        };
        let generation = context.generation.clone();
        let Some(function) = function else {
            send::clear_forwarder(generation.id());
            return OK;
        };
        let forwarder = Forwarder {
            function,
            user: user as usize,
        };
        let forward: send::Forward = Box::new(move |account, destination, source| {
            let _guard = generation.try_enter()?;
            let (envelope, files) = sealed_by(&[], |_, names, bytes| {
                // SAFETY: the plugin registered `function` with `user`; the
                // message and sinks outlive the call.
                unsafe {
                    (forwarder.function)(
                        forwarder.user as *mut c_void,
                        account,
                        destination,
                        PcStr::from_borrowed(source),
                        names,
                        bytes,
                    )
                }
            })?;
            Some(send::Sealed { envelope, files })
        });
        match send::set_forwarder(context.generation.id(), forward) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                UNSUPPORTED
            }
        }
    })
}

pub(super) unsafe extern "C" fn set_edit_sealer(
    context: *mut c_void,
    function: Option<SealEditFn>,
    user: *mut c_void,
) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:read", "messages:rewrite", "messages:files"]) else {
            return DENIED;
        };
        let generation = context.generation.clone();
        let Some(function) = function else {
            send::clear_edit_sealer(generation.id());
            return OK;
        };
        let user = user as usize;
        let seal: send::SealEdit = Box::new(move |account, channel, message, text| {
            let _guard = generation.try_enter()?;
            let (envelope, files) = sealed_by(&[], |_, names, bytes| {
                // SAFETY: the plugin registered `function` with `user`; the
                // text and sinks outlive the call.
                unsafe {
                    function(
                        user as *mut c_void,
                        account,
                        channel,
                        message,
                        PcStr::from_borrowed(text),
                        names,
                        bytes,
                    )
                }
            })?;
            Some(send::Sealed { envelope, files })
        });
        match send::set_edit_sealer(context.generation.id(), seal) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line("messaging", "ERROR", &error);
                UNSUPPORTED
            }
        }
    })
}

pub(super) unsafe extern "C" fn invalidate_projections(context: *mut c_void) -> Status {
    catch_host_status(|| {
        let Ok((_context, _guard)) = enter(context, &["messages:display"]) else {
            return DENIED;
        };
        crate::projection::invalidate_all();
        OK
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn open_sealed(
    context: *mut c_void,
    channel: u64,
    attachment: u64,
    url: PcStr,
    size: usize,
    key: PcBytes,
    nonce: PcBytes,
    aad: PcBytes,
    prefix: usize,
    sink: *const BytesSinkV1,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let Ok((context, _guard)) = enter(context, &["messages:read", "messages:files"]) else {
            return DENIED;
        };
        let Ok(url) = pc_str(url, "attachment url") else {
            return INVALID_ARGUMENT;
        };
        // SAFETY: the plugin lends these for this call.
        let (Ok(key), Ok(nonce), Ok(aad)) = (unsafe { key.as_slice() }, unsafe { nonce.as_slice() }, unsafe { aad.as_slice() }) else {
            return INVALID_ARGUMENT;
        };
        let (Ok(key), Ok(nonce)) = (<&[u8; 32]>::try_from(key), <&[u8; 12]>::try_from(nonce)) else {
            return INVALID_ARGUMENT;
        };
        if aad.len() > crate::sealed::MAX_AAD || prefix > protoncord_phoenix_api::MAX_OPENED_PREFIX {
            return INVALID_ARGUMENT;
        }
        let started = std::time::Instant::now();
        let owner = context.generation.id();
        let going = || context.generation.is_active();
        let opened = crate::sealed::open(owner, channel, attachment, url, size, key, nonce, aad, prefix, &going);
        if !going() {
            // What a plugin leaves is dropped as it unloads, which this
            // file came after.
            crate::sealed::revoke(owner);
            return INVALID_STATE;
        }
        match opened {
            Ok(answer) => {
                context.logger.line(
                    "messaging",
                    "INFO",
                    &format!("opened a {size}-byte encrypted file in {} ms", started.elapsed().as_millis()),
                );
                let packed = answer.packed();
                // SAFETY: checked non-null; the plugin keeps the sink alive for this call.
                let sink = unsafe { &*sink };
                unsafe { (sink.write)(sink.context, PcBytes::from_borrowed(&packed)) };
                OK
            }
            Err(error) => {
                context.logger.line(
                    "messaging",
                    "WARN",
                    &format!("cannot open attachment {attachment} in conversation {channel}: {error}"),
                );
                match error {
                    crate::sealed::OpenError::Size => INVALID_ARGUMENT,
                    crate::sealed::OpenError::Fetch(_) => ERROR,
                    crate::sealed::OpenError::NotSealed => CONFLICT,
                }
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn serve_opened(
    context: *mut c_void,
    handle: u64,
    message: u64,
    index: usize,
    offset: usize,
    name: PcStr,
    mime: PcStr,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let Ok((context, _guard)) = enter(context, &["messages:files", "messages:display"]) else {
            return DENIED;
        };
        let owner = context.generation.id();
        let (Ok(name), Ok(mime)) = (pc_str(name, "name"), pc_str(mime, "mime")) else {
            crate::sealed::discard(owner, handle);
            return INVALID_ARGUMENT;
        };
        let served = crate::sealed::serve(owner, handle, message, index, offset, name, mime);
        if !context.generation.is_active() {
            // As for a file opened too late: see `open_sealed`.
            crate::media::revoke_generation(owner);
            return INVALID_STATE;
        }
        match served {
            Ok(json) => {
                write_text(sink, &json);
                OK
            }
            Err(error) => {
                context.logger.line("messaging", "WARN", error);
                NOT_FOUND
            }
        }
    })
}

pub(super) unsafe extern "C" fn discard_opened(context: *mut c_void, handle: u64) -> Status {
    catch_host_status(|| {
        let Ok((context, _guard)) = enter(context, &["messages:files"]) else {
            return DENIED;
        };
        if crate::sealed::discard(context.generation.id(), handle) { OK } else { NOT_FOUND }
    })
}

pub(super) unsafe extern "C" fn reproject(context: *mut c_void, channel: u64, message: u64) -> Status {
    catch_host_status(|| {
        let Ok((_context, _guard)) = enter(context, &["messages:display"]) else {
            return DENIED;
        };
        if channel == 0 || message == 0 {
            return INVALID_ARGUMENT;
        }
        crate::projection::reproject(channel, message);
        OK
    })
}
