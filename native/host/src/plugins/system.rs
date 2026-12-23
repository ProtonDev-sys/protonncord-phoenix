//! `protoncord.net`, `protoncord.desktop` and `protoncord.devices`: what a
//! plugin asks the host to do on the PC for it, each call checked against
//! what the user approved for that plugin.

use super::{
    MAX_BYTES, PluginContext,
    extensions::enter,
    generation::{catch_boundary, catch_host_status},
    pc_bytes, pc_str,
};
use crate::{desktop, devices, net, programs};
use protoncord_phoenix_api::{
    BUFFER_TOO_SMALL, BytesSinkV1, CANCELLED, CONFLICT, DENIED, DIALOG_BUTTON, DIALOG_CLOSED,
    DIALOG_INVALIDATED, DIALOG_MARKDOWN, DIALOG_MAX_BUTTONS, DesktopActiveFn, DesktopDialogV1, ERROR,
    INVALID_ARGUMENT, INVALID_HANDLE, INVALID_STATE, MAX_ASK_REASON, MAX_ASKED, MAX_CLIPBOARD_TEXT, MAX_RUN_ARGUMENTS, MAX_RUN_ENVIRONMENT, NOT_FOUND, NetRequestV1, OK,
    PcBytes,
    PcHandle, PcStr, RunRequestV1,
    SECURITY_KEY_HMAC_SECRET, SECURITY_KEY_LARGE_BLOB, SecurityKeyRequestV1, SecurityKeyResultV1, Status,
    TIMEOUT, TextSinkV1, UNSUPPORTED, USB_MAX_ENDPOINTS, UsbDeviceV1, UsbEndpointV1, UsbInterfaceV1,
};
use protoncord_sandbox::grants::{self, Scopes};
use std::{
    collections::HashMap,
    ffi::c_void,
    path::{Component, Path},
    sync::{LazyLock, Mutex, PoisonError, atomic::Ordering},
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// How long after a click of something of the plugin's the clipboard and
/// Notepad are its to use.
const CLICK_MS: u64 = 5_000;
/// The most dialogs one plugin may have open at once.
const MAX_DIALOGS: usize = 2;
/// The most a USB read may ask for at once.
const MAX_USB_READ: u32 = 1 << 20;

/// What each plugin, by its ID, asked for while it ran and the user allowed,
/// besides its manifest's: set from what they decided each time the
/// plugins are gone over, and at once when they allow more.
static ASKED: LazyLock<Mutex<HashMap<String, Scopes>>> = LazyLock::new(Mutex::default);

/// Sets what the plugin `id` holds besides its manifest's.
pub(super) fn set_asked(id: &str, scopes: Scopes) {
    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    if scopes.is_empty() {
        asked.remove(id);
    } else {
        asked.insert(id.to_owned(), scopes);
    }
}

fn asked_allows(context: &PluginContext, allows: impl Fn(&Scopes) -> bool) -> bool {
    ASKED.lock().unwrap_or_else(PoisonError::into_inner).get(&context.id).is_some_and(allows)
}

/// Whether the plugin may run `program`: its manifest lists it, or the
/// user allowed it while it ran, and they left it on.
fn allows_run(context: &PluginContext, program: &str) -> bool {
    context.granted().scopes.allows_run(program) || asked_allows(context, |scopes| scopes.allows_run(program))
}

/// A structure a plugin lends, if it is at least the size this host knows.
///
/// # Safety
/// A non-null `pointer` must be readable for the size its first field gives.
unsafe fn lent<'a, T>(pointer: *const T) -> Option<&'a T> {
    if pointer.is_null() || !pointer.is_aligned() {
        return None;
    }
    // SAFETY: every such structure starts with its own size.
    let size = unsafe { pointer.cast::<u32>().read() } as usize;
    // SAFETY: the plugin says the structure is at least this large.
    (size >= size_of::<T>()).then(|| unsafe { &*pointer })
}

pub(super) fn clicked(context: &PluginContext) -> bool {
    let clicked = context.clicked.load(Ordering::Relaxed);
    clicked != 0 && super::now_ms().saturating_sub(clicked) <= CLICK_MS
}

/// Whether the plugin still wants what it asked for: it is still loaded, and
/// its own `active`, if it gave one, says so.
fn wanted(context: &PluginContext, active: Option<DesktopActiveFn>, user: *mut c_void) -> impl Fn() -> bool {
    let user = user as usize;
    move || {
        context.generation.is_active()
            && active.is_none_or(|active| {
                // SAFETY: the plugin lends `active` and `user` for the call
                // that this closure does not outlive.
                catch_boundary(|| unsafe { active(user as *mut c_void) }).is_some_and(|still| still != 0)
            })
    }
}

/// Counts a dialog as open until dropped.
struct Showing<'a>(&'a PluginContext);

impl<'a> Showing<'a> {
    fn begin(context: &'a PluginContext) -> Option<Self> {
        let mut open = context.dialogs.load(Ordering::Acquire);
        while open < MAX_DIALOGS {
            match context.dialogs.compare_exchange_weak(open, open + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self(context)),
                Err(now) => open = now,
            }
        }
        None
    }
}

impl Drop for Showing<'_> {
    fn drop(&mut self) {
        self.0.dialogs.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What the user knows a plugin by.
fn called(context: &PluginContext) -> &str {
    match context.granted().name.as_str() {
        "" => context.id.as_str(),
        name => name,
    }
}

/// A title that says whose window it is, whatever the plugin calls it.
fn titled<'a>(context: &'a PluginContext, title: &'a str) -> Option<desktop::Titled<'a>> {
    let title = title.trim();
    (title.chars().count() <= 120 && !title.chars().any(char::is_control))
        .then(|| desktop::Titled { title, plugin: called(context) })
}

fn label(text: &str) -> bool {
    (1..=40).contains(&text.chars().count()) && !text.chars().any(char::is_control)
}

pub(super) unsafe extern "C" fn net_request(
    context: *mut c_void,
    request: *const NetRequestV1,
    status: *mut u32,
    sink: *const BytesSinkV1,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "net") {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the request for this call.
        let Some(request) = (unsafe { lent(request) }) else {
            return INVALID_ARGUMENT;
        };
        if status.is_null() || sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (Ok(method), Ok(url), Ok(headers), Ok(body)) = (
            pc_str(request.method, "method"),
            pc_str(request.url, "URL"),
            pc_str(request.headers, "headers"),
            pc_bytes(request.body),
        ) else {
            return INVALID_ARGUMENT;
        };
        let scopes = &context.granted().scopes;
        let answer = net::plugin_request(
            context.generation.id(),
            &|host| scopes.allows_host(host) || asked_allows(context, |asked| asked.allows_host(host)),
            method,
            url,
            headers,
            body,
            request.timeout_ms,
            request.max_response,
        );
        match answer {
            Ok((code, body)) => {
                // SAFETY: both were checked above and are the plugin's to
                // write through for this call.
                unsafe {
                    status.write(code);
                    let sink = &*sink;
                    (sink.write)(sink.context, PcBytes::from_borrowed(&body));
                }
                OK
            }
            Err(net::Refused::Invalid(why)) => {
                context.logger.line(&context.id, "WARN", &format!("request refused: {why}"));
                INVALID_ARGUMENT
            }
            Err(net::Refused::Host) => {
                context.logger.line(&context.id, "WARN", "request refused: not a host this plugin was approved for");
                DENIED
            }
            Err(net::Refused::Timeout) => TIMEOUT,
            Err(net::Refused::TooLarge) => BUFFER_TOO_SMALL,
            Err(net::Refused::Revoked) => INVALID_STATE,
            Err(net::Refused::Failed(error)) => {
                context.logger.line(&context.id, "WARN", &format!("request failed: {error}"));
                ERROR
            }
        }
    })
}

pub(super) unsafe extern "C" fn desktop_clipboard_text(context: *mut c_void, sink: *const TextSinkV1) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        if !context.granted().scopes.allows_desktop("clipboard") || !clicked(context) {
            return DENIED;
        }
        let Some(text) = desktop::clipboard_text() else {
            return NOT_FOUND;
        };
        // SAFETY: the sink is the plugin's to write through for this call.
        unsafe {
            let sink = &*sink;
            (sink.write)(sink.context, PcStr::from_borrowed(&text));
        }
        OK
    })
}

pub(super) unsafe extern "C" fn desktop_set_clipboard_text(context: *mut c_void, text: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(text) = pc_str(text, "clipboard text") else {
            return INVALID_ARGUMENT;
        };
        if text.len() > MAX_CLIPBOARD_TEXT {
            return INVALID_ARGUMENT;
        }
        if !context.granted().scopes.allows_desktop("clipboard") || !clicked(context) {
            return DENIED;
        }
        if desktop::set_clipboard_text(crate::window::handle(), text) {
            crate::overlay::copied();
            OK
        } else {
            ERROR
        }
    })
}

pub(super) unsafe extern "C" fn desktop_open_link(context: *mut c_void, url: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(url) = pc_str(url, "link") else {
            return INVALID_ARGUMENT;
        };
        if !desktop::is_web_link(url) {
            return INVALID_ARGUMENT;
        }
        if !context.granted().scopes.allows_desktop("links") || !clicked(context) {
            return DENIED;
        }
        if desktop::open_link(url) { OK } else { ERROR }
    })
}

pub(super) unsafe extern "C" fn desktop_run(
    context: *mut c_void,
    request: *const RunRequestV1,
    exit_code: *mut i32,
    output: *const BytesSinkV1,
    errors: *const BytesSinkV1,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the request for this call; one built
        // before `environment` is shorter and has none.
        let Some(request) = (unsafe { RunRequestV1::lent(request) }) else {
            return INVALID_ARGUMENT;
        };
        if exit_code.is_null() || output.is_null() {
            return INVALID_ARGUMENT;
        }
        let (Ok(program), Ok(arguments), Ok(input), Ok(environment), Ok(output_file)) = (
            pc_str(request.program, "program"),
            pc_str(request.arguments, "arguments"),
            pc_bytes(request.input),
            pc_str(request.environment, "environment"),
            pc_str(request.output_file, "output file"),
        ) else {
            return INVALID_ARGUMENT;
        };
        // One of the plugin's own files, by its name there and nothing more.
        let output_file = match output_file {
            "" => None,
            name => {
                let mut parts = Path::new(name).components();
                if !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) || name.contains(':') {
                    return INVALID_ARGUMENT;
                }
                Some(context.data_dir.join(name))
            }
        };
        if !protoncord_sandbox::grants::valid_program(program)
            || arguments.len() > MAX_RUN_ARGUMENTS
            || environment.len() > MAX_RUN_ENVIRONMENT
        {
            return INVALID_ARGUMENT;
        }
        if !allows_run(context, program) {
            context.logger.line(&context.id, "WARN", "run refused: not a program this plugin was approved for");
            return DENIED;
        }
        let (arguments, environment) = match (programs::arguments(arguments), programs::environment(program, environment)) {
            (Ok(arguments), Ok(environment)) => (arguments, environment),
            (Err(refused), _) | (_, Err(refused)) => {
                context.logger.line(&context.id, "WARN", &format!("run refused: {refused:?}"));
                return INVALID_ARGUMENT;
            }
        };
        let started = std::time::Instant::now();
        let ran = programs::run(
            context.generation.id(),
            program,
            &arguments,
            &environment,
            input,
            &context.data_dir,
            output_file.as_deref(),
            request.timeout_ms,
            request.max_output,
        );
        // What it was given and what it printed are the plugin's: only how
        // it went is logged.
        let took = started.elapsed().as_millis();
        match ran {
            Ok(ran) => {
                context.logger.line(&context.id, "INFO", &format!("ran {program}: exit code {} after {took} ms", ran.code));
                // SAFETY: the pointers were checked above, the error sink is
                // optional, and all are the plugin's to write through for
                // this call.
                unsafe {
                    exit_code.write(ran.code);
                    let output = &*output;
                    (output.write)(output.context, PcBytes::from_borrowed(&ran.output));
                    if let Some(errors) = errors.as_ref() {
                        (errors.write)(errors.context, PcBytes::from_borrowed(&ran.errors));
                    }
                }
                OK
            }
            Err(refused) => {
                // What is not installed is looked for by running it.
                if refused == programs::Refused::Missing {
                    context.logger.line(&context.id, "INFO", &format!("{program} was not found, so it did not run"));
                } else {
                    context.logger.line(&context.id, "WARN", &format!("run of {program} ended without an answer after {took} ms: {refused:?}"));
                }
                match refused {
                    programs::Refused::Invalid(_) => INVALID_ARGUMENT,
                    programs::Refused::Missing => NOT_FOUND,
                    programs::Refused::Timeout => TIMEOUT,
                    programs::Refused::TooLarge => BUFFER_TOO_SMALL,
                    programs::Refused::Revoked => INVALID_STATE,
                    programs::Refused::Busy => CONFLICT,
                    programs::Refused::Failed(_) => ERROR,
                }
            }
        }
    })
}

/// Starts a program as `desktop_run` does and leaves it running.
pub(super) unsafe extern "C" fn desktop_start(context: *mut c_void, request: *const RunRequestV1, handle: *mut u64) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the request for this call.
        let Some(request) = (unsafe { RunRequestV1::lent(request) }) else {
            return INVALID_ARGUMENT;
        };
        if handle.is_null() {
            return INVALID_ARGUMENT;
        }
        let (Ok(program), Ok(arguments), Ok(input), Ok(environment)) = (
            pc_str(request.program, "program"),
            pc_str(request.arguments, "arguments"),
            pc_bytes(request.input),
            pc_str(request.environment, "environment"),
        ) else {
            return INVALID_ARGUMENT;
        };
        if !protoncord_sandbox::grants::valid_program(program)
            || arguments.len() > MAX_RUN_ARGUMENTS
            || environment.len() > MAX_RUN_ENVIRONMENT
            || input.len() > protoncord_phoenix_api::MAX_PROCESS_WRITE
        {
            return INVALID_ARGUMENT;
        }
        if !allows_run(context, program) {
            context.logger.line(&context.id, "WARN", "start refused: not a program this plugin was approved for");
            return DENIED;
        }
        let (arguments, environment) = match (programs::arguments(arguments), programs::environment(program, environment)) {
            (Ok(arguments), Ok(environment)) => (arguments, environment),
            (Err(refused), _) | (_, Err(refused)) => {
                context.logger.line(&context.id, "WARN", &format!("start refused: {refused:?}"));
                return INVALID_ARGUMENT;
            }
        };
        let owner = context.generation.id();
        match programs::start(owner, program, &arguments, &environment, input, &context.data_dir) {
            Ok(started) => {
                if !context.generation.is_active() {
                    programs::revoke(owner);
                    return INVALID_STATE;
                }
                context.logger.line(&context.id, "INFO", &format!("started {program}, left running"));
                // SAFETY: checked above; the plugin's to write through.
                unsafe { handle.write(started) };
                OK
            }
            Err(refused) => {
                if refused == programs::Refused::Missing {
                    context.logger.line(&context.id, "INFO", &format!("{program} was not found, so it did not start"));
                } else {
                    context.logger.line(&context.id, "WARN", &format!("{program} did not start: {refused:?}"));
                }
                match refused {
                    programs::Refused::Invalid(_) => INVALID_ARGUMENT,
                    programs::Refused::Missing => NOT_FOUND,
                    programs::Refused::Busy => CONFLICT,
                    programs::Refused::Timeout | programs::Refused::TooLarge | programs::Refused::Failed(_) => ERROR,
                    programs::Refused::Revoked => INVALID_STATE,
                }
            }
        }
    })
}

pub(super) unsafe extern "C" fn desktop_write(context: *mut c_void, handle: u64, bytes: PcBytes) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(bytes) = pc_bytes(bytes) else { return INVALID_ARGUMENT };
        if bytes.len() > protoncord_phoenix_api::MAX_PROCESS_WRITE {
            return INVALID_ARGUMENT;
        }
        if programs::write(context.generation.id(), handle, bytes) { OK } else { NOT_FOUND }
    })
}

pub(super) unsafe extern "C" fn desktop_read(context: *mut c_void, handle: u64, timeout_ms: u32, sink: *const BytesSinkV1) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() || timeout_ms > protoncord_phoenix_api::MAX_PROCESS_WAIT_MS {
            return INVALID_ARGUMENT;
        }
        let wait = std::time::Duration::from_millis(u64::from(timeout_ms));
        match programs::read(context.generation.id(), handle, wait, protoncord_phoenix_api::MAX_PROCESS_READ) {
            Ok(bytes) => {
                // SAFETY: checked above; the plugin lends the sink for this call.
                unsafe { ((*sink).write)((*sink).context, PcBytes::from_borrowed(&bytes)) };
                OK
            }
            Err(programs::Unread::Waited) => TIMEOUT,
            Err(programs::Unread::Ended) => {
                if let Some((program, code)) = programs::ended(context.generation.id(), handle) {
                    let how = code.map_or_else(|| "without an exit code".to_owned(), |code| format!("with exit code {code:#x}"));
                    context.logger.line(&context.id, "INFO", &format!("{program} ended {how}"));
                }
                NOT_FOUND
            }
        }
    })
}

pub(super) unsafe extern "C" fn desktop_end(context: *mut c_void, handle: u64) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if programs::end(context.generation.id(), handle) { OK } else { NOT_FOUND }
    })
}

pub(super) unsafe extern "C" fn desktop_edit_file(context: *mut c_void, name: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(name) = pc_str(name, "file name") else {
            return INVALID_ARGUMENT;
        };
        if !context.granted().scopes.allows_desktop("edit") || !clicked(context) {
            return DENIED;
        }
        // One of the plugin's own files, by its name there and nothing more.
        let mut parts = Path::new(name).components();
        if !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) || name.contains(':') {
            return INVALID_ARGUMENT;
        }
        let file = context.data_dir.join(name);
        match desktop::read(&file, MAX_BYTES as u64) {
            Ok(Some(_)) => {}
            Ok(None) => return NOT_FOUND,
            Err(_) => return DENIED,
        }
        match desktop::edit(&file) {
            Ok(()) => OK,
            Err(error) => {
                context.logger.line(&context.id, "WARN", &format!("cannot open Notepad: {error}"));
                ERROR
            }
        }
    })
}

pub(super) unsafe extern "C" fn desktop_show(
    context: *mut c_void,
    dialog: *const DesktopDialogV1,
    outcome: *mut u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the dialog for this call.
        let Some(dialog) = (unsafe { lent(dialog) }) else {
            return INVALID_ARGUMENT;
        };
        if outcome.is_null() || dialog.flags & !DIALOG_MARKDOWN != 0 {
            return INVALID_ARGUMENT;
        }
        if !context.granted().scopes.allows_desktop("dialogs") {
            return DENIED;
        }
        let (Ok(title), Ok(body), Ok(buttons), Ok(image)) = (
            pc_str(dialog.title, "dialog title"),
            pc_str(dialog.body, "dialog text"),
            pc_str(dialog.buttons, "dialog buttons"),
            pc_bytes(dialog.image),
        ) else {
            return INVALID_ARGUMENT;
        };
        let buttons: Vec<&str> = if buttons.is_empty() { Vec::new() } else { buttons.split('\n').collect() };
        let Some(title) = titled(context, title) else {
            return INVALID_ARGUMENT;
        };
        if buttons.len() > DIALOG_MAX_BUTTONS || !buttons.iter().all(|button| label(button)) {
            return INVALID_ARGUMENT;
        }
        let Some(_showing) = Showing::begin(context) else {
            return CONFLICT;
        };
        let active = wanted(context, dialog.active, dialog.user);
        let image = (!image.is_empty()).then_some(image);
        let shown = desktop::show(&title, body, dialog.flags & DIALOG_MARKDOWN != 0, &buttons, image, &active);
        let code = match shown {
            Ok(desktop::Outcome::Closed) => DIALOG_CLOSED,
            Ok(desktop::Outcome::Invalidated) => DIALOG_INVALIDATED,
            Ok(desktop::Outcome::Button(place)) => {
                // A button of the plugin's window is something of its own
                // the user clicked, as a menu item or a settings button is.
                context.clicked.store(super::now_ms(), Ordering::Relaxed);
                DIALOG_BUTTON + place as u32
            }
            Err(desktop::Refused::Image) => return UNSUPPORTED,
            Err(desktop::Refused::Failed(why)) => {
                context.logger.line(&context.id, "WARN", &format!("cannot show its window: {why}"));
                return ERROR;
            }
        };
        // SAFETY: checked above; the plugin's to write for this call.
        unsafe { outcome.write(code) };
        OK
    })
}

pub(super) unsafe extern "C" fn desktop_ask(
    context: *mut c_void,
    title: PcStr,
    accept: PcStr,
    active: Option<DesktopActiveFn>,
    user: *mut c_void,
    sink: *const TextSinkV1,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        if !context.granted().scopes.allows_desktop("dialogs") {
            return DENIED;
        }
        let (Ok(title), Ok(accept)) = (pc_str(title, "dialog title"), pc_str(accept, "dialog button")) else {
            return INVALID_ARGUMENT;
        };
        let Some(title) = titled(context, title) else {
            return INVALID_ARGUMENT;
        };
        if !label(accept) {
            return INVALID_ARGUMENT;
        }
        let Some(_showing) = Showing::begin(context) else {
            return CONFLICT;
        };
        match desktop::ask(&title, accept, &wanted(context, active, user)) {
            Ok(Some(text)) => {
                // Its accept button is something of the plugin's the user
                // clicked, as a dialog's buttons are.
                context.clicked.store(super::now_ms(), Ordering::Relaxed);
                // SAFETY: the sink is the plugin's to write through for this call.
                unsafe {
                    let sink = &*sink;
                    (sink.write)(sink.context, PcStr::from_borrowed(&text));
                }
                OK
            }
            Ok(None) => CANCELLED,
            Err(why) => {
                context.logger.line(&context.id, "WARN", &format!("cannot ask for text: {why}"));
                ERROR
            }
        }
    })
}

/// The most bytes `save_file` writes: more than other calls carry, as an
/// archive of downloads can be large, yet within the sandbox's 256 MiB
/// frames.
const MAX_SAVE: usize = 192 << 20;

pub(super) unsafe extern "C" fn desktop_save_file(context: *mut c_void, name: PcStr, bytes: PcBytes) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if !context.granted().scopes.allows_desktop("save") {
            return DENIED;
        }
        // SAFETY: the plugin lends the bytes for this call.
        let bytes = if bytes.length <= MAX_SAVE { unsafe { bytes.as_slice() }.ok() } else { None };
        let (Ok(name), Some(bytes)) = (pc_str(name, "file name"), bytes) else {
            return INVALID_ARGUMENT;
        };
        let Some((name, extension)) = desktop::file_name(name) else {
            return INVALID_ARGUMENT;
        };
        let Some(_showing) = Showing::begin(context) else {
            return CONFLICT;
        };
        let generation = &context.generation;
        match desktop::save(&name, &extension, bytes, &|| generation.is_active()) {
            Ok(true) => OK,
            Ok(false) => CANCELLED,
            Err(why) => {
                context.logger.line(&context.id, "WARN", &format!("cannot save a file: {why}"));
                ERROR
            }
        }
    })
}

pub(super) unsafe extern "C" fn desktop_read_file(
    context: *mut c_void,
    path: PcStr,
    max: u64,
    sink: *const BytesSinkV1,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let Ok(path) = pc_str(path, "file path") else {
            return INVALID_ARGUMENT;
        };
        let path = match context.granted().scopes.wanted(path) {
            Ok(Some(path)) => path,
            Ok(None) => return NOT_FOUND,
            Err(super::grants::Refused) => return DENIED,
        };
        match desktop::read(&path, max.min(MAX_BYTES as u64)) {
            Ok(Some(bytes)) => {
                // SAFETY: the sink is the plugin's to write through for this call.
                unsafe {
                    let sink = &*sink;
                    (sink.write)(sink.context, PcBytes::from_borrowed(&bytes));
                }
                OK
            }
            Ok(None) => NOT_FOUND,
            Err(true) => BUFFER_TOO_SMALL,
            Err(false) => DENIED,
        }
    })
}

/// `desktop.protect` and `desktop.unprotect`.
fn desktop_windows(context: *mut c_void, data: PcBytes, entropy: PcBytes, sink: *const BytesSinkV1, protect: bool) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if sink.is_null() {
            return INVALID_ARGUMENT;
        }
        let (Ok(data), Ok(entropy)) = (pc_bytes(data), pc_bytes(entropy)) else {
            return INVALID_ARGUMENT;
        };
        if !context.granted().scopes.allows_desktop("protected") {
            return DENIED;
        }
        let Some(output) = super::secrets::windows(data, entropy, protect) else {
            return ERROR;
        };
        // SAFETY: the sink is the plugin's to write through for this call.
        unsafe {
            let sink = &*sink;
            (sink.write)(sink.context, PcBytes::from_borrowed(&output));
        }
        OK
    })
}

pub(super) unsafe extern "C" fn desktop_protect(
    context: *mut c_void,
    data: PcBytes,
    entropy: PcBytes,
    sink: *const BytesSinkV1,
) -> Status {
    desktop_windows(context, data, entropy, sink, true)
}

pub(super) unsafe extern "C" fn desktop_unprotect(
    context: *mut c_void,
    data: PcBytes,
    entropy: PcBytes,
    sink: *const BytesSinkV1,
) -> Status {
    desktop_windows(context, data, entropy, sink, false)
}

pub(super) unsafe extern "C" fn devices_security_key(
    context: *mut c_void,
    request: *const SecurityKeyRequestV1,
    result: *const SecurityKeyResultV1,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "devices") {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends both for this call.
        let (Some(request), Some(result)) = (unsafe { lent(request) }, unsafe { lent(result) }) else {
            return INVALID_ARGUMENT;
        };
        let (Ok(relying_party), Ok(client_data), Ok(credential), Ok(salt)) = (
            pc_str(request.relying_party, "relying party"),
            pc_str(request.client_data, "client data"),
            pc_bytes(request.credential),
            pc_bytes(request.hmac_salt),
        ) else {
            return INVALID_ARGUMENT;
        };
        if !context.granted().scopes.allows_relying_party(relying_party) {
            return DENIED;
        }
        let secret = match (request.flags, <&[u8; 32]>::try_from(salt)) {
            (0, _) if salt.is_empty() => devices::Secret::None,
            (SECURITY_KEY_LARGE_BLOB, _) if salt.is_empty() => devices::Secret::LargeBlob,
            (SECURITY_KEY_HMAC_SECRET, Ok(salt)) => devices::Secret::Hmac(salt),
            _ => return INVALID_ARGUMENT,
        };
        if !(1..=1024).contains(&credential.len())
            || !(1..=4096).contains(&client_data.len())
            || request.attachment > 2
            || request.user_verification > 3
        {
            return INVALID_ARGUMENT;
        }
        let window = if context.window_handle.is_null() {
            // SAFETY: plain call.
            unsafe { GetForegroundWindow() }
        } else {
            context.window_handle
        };
        let generation = &context.generation;
        let answer = devices::security_key(
            generation.id(),
            window,
            &devices::KeyRequest {
                relying_party,
                client_data,
                credential,
                secret,
                attachment: request.attachment,
                user_verification: request.user_verification,
                timeout_ms: request.timeout_ms,
            },
            &|| generation.is_active(),
        );
        match answer {
            Ok(answer) => {
                // SAFETY: the four sinks are the plugin's to write through
                // for this call.
                unsafe {
                    for (sink, bytes) in [
                        (&result.authenticator_data, &answer.authenticator_data),
                        (&result.signature, &answer.signature),
                        (&result.credential, &answer.credential),
                        (&result.secret, &*answer.secret),
                    ] {
                        (sink.write)(sink.context, PcBytes::from_borrowed(bytes));
                    }
                }
                OK
            }
            Err(status) => status,
        }
    })
}

/// Reports how a USB call went, with Windows' own error if the plugin
/// wants it.
fn reported<T>(result: Result<T, devices::UsbFailure>, os_error: *mut u32, done: impl FnOnce(T)) -> Status {
    let (status, code) = match result {
        Ok(value) => {
            done(value);
            (OK, 0)
        }
        Err(failure) => (failure.status, failure.os_error),
    };
    if !os_error.is_null() {
        // SAFETY: a non-null `os_error` is the plugin's to write for this call.
        unsafe { os_error.write(code) };
    }
    status
}

pub(super) unsafe extern "C" fn devices_usb_open(
    context: *mut c_void,
    device: *const UsbDeviceV1,
    handle: *mut PcHandle,
    os_error: *mut u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "devices") {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the device for this call.
        let Some(device) = (unsafe { lent(device) }) else {
            return INVALID_ARGUMENT;
        };
        if handle.is_null() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: checked above; the plugin's to write for this call.
        unsafe { handle.write(INVALID_HANDLE) };
        if !context.granted().scopes.allows_usb(device.vendor, device.product) {
            return DENIED;
        }
        let opened = devices::usb_open(
            context.generation.id(),
            device.interface_guid,
            device.vendor,
            device.product,
            device.interface,
        );
        // A plugin unloaded meanwhile keeps nothing open.
        if !context.generation.is_active() {
            devices::revoke(context.generation.id());
            return INVALID_STATE;
        }
        // SAFETY: as above.
        reported(opened, os_error, |opened| unsafe { handle.write(opened) })
    })
}

pub(super) unsafe extern "C" fn devices_usb_describe(
    context: *mut c_void,
    handle: PcHandle,
    interface: *mut UsbInterfaceV1,
    os_error: *mut u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "devices") {
            Ok(values) => values,
            Err(status) => return status,
        };
        // SAFETY: the plugin lends the structure for this call.
        if unsafe { lent(interface.cast_const()) }.is_none() {
            return INVALID_ARGUMENT;
        }
        reported(devices::usb_describe(context.generation.id(), handle), os_error, |described| {
            let mut endpoints = [UsbEndpointV1::default(); USB_MAX_ENDPOINTS];
            for (slot, endpoint) in endpoints.iter_mut().zip(&described.endpoints) {
                *slot = UsbEndpointV1 {
                    address: endpoint.address,
                    kind: endpoint.kind,
                    max_packet: endpoint.max_packet,
                };
            }
            // SAFETY: checked above to be at least this structure, and the
            // plugin's to write for this call. Its size is left as given.
            unsafe {
                (&raw mut (*interface).class).write(described.class);
                (&raw mut (*interface).subclass).write(described.subclass);
                (&raw mut (*interface).protocol).write(described.protocol);
                (&raw mut (*interface).endpoint_count).write(described.endpoints.len().min(USB_MAX_ENDPOINTS) as u8);
                (&raw mut (*interface).endpoints).write(endpoints);
            }
        })
    })
}

pub(super) unsafe extern "C" fn devices_usb_write(
    context: *mut c_void,
    handle: PcHandle,
    endpoint: u8,
    timeout_ms: u32,
    bytes: PcBytes,
    sent: *mut u32,
    os_error: *mut u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "devices") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(bytes) = pc_bytes(bytes) else {
            return INVALID_ARGUMENT;
        };
        if sent.is_null() {
            return INVALID_ARGUMENT;
        }
        let written = devices::usb_write(context.generation.id(), handle, endpoint, timeout_ms, bytes);
        // SAFETY: checked above; the plugin's to write for this call.
        reported(written, os_error, |count| unsafe { sent.write(count) })
    })
}

pub(super) unsafe extern "C" fn devices_usb_read(
    context: *mut c_void,
    handle: PcHandle,
    endpoint: u8,
    timeout_ms: u32,
    buffer: *mut u8,
    capacity: u32,
    received: *mut u32,
    os_error: *mut u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "devices") {
            Ok(values) => values,
            Err(status) => return status,
        };
        if buffer.is_null() || received.is_null() || !(1..=MAX_USB_READ).contains(&capacity) {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the plugin lends `capacity` writable bytes for this call.
        let buffer = unsafe { std::slice::from_raw_parts_mut(buffer, capacity as usize) };
        let read = devices::usb_read(context.generation.id(), handle, endpoint, timeout_ms, buffer);
        // SAFETY: checked above; the plugin's to write for this call.
        reported(read, os_error, |count| unsafe { received.write(count) })
    })
}

pub(super) unsafe extern "C" fn devices_usb_reset(
    context: *mut c_void,
    handle: PcHandle,
    endpoint: u8,
    os_error: *mut u32,
) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "devices") {
            Ok(values) => values,
            Err(status) => return status,
        };
        reported(devices::usb_reset(context.generation.id(), handle, endpoint), os_error, |()| ())
    })
}

pub(super) unsafe extern "C" fn devices_usb_close(context: *mut c_void, handle: PcHandle) -> Status {
    catch_host_status(|| {
        // SAFETY: the context is the owner of this interface table.
        let Some(context) = (unsafe { context.cast::<PluginContext>().as_ref() }) else {
            return INVALID_ARGUMENT;
        };
        // Closing is allowed while unloading, which is when destructors run.
        if devices::usb_close(context.generation.id(), handle) { OK } else { NOT_FOUND }
    })
}

/// The entries a plugin wrote one a line, trimmed, without empty lines.
fn entry_lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect()
}

/// What the user is asked: may the plugin called `name` have `wanted`?
fn question(name: &str, wanted: &[String], reason: &str) -> crate::overlay::Question {
    let of = |kind: &str| -> Vec<String> {
        wanted.iter().filter_map(|entry| entry.strip_prefix(kind)?.strip_prefix(':')).map(str::to_owned).collect()
    };
    let (programs, sites) = (of("run"), of("net"));
    let title = match (programs.as_slice(), sites.as_slice()) {
        ([program], []) => format!("Let {name} run {program}?"),
        (programs, []) => format!("Let {name} run {} programs?", programs.len()),
        ([], [site]) => format!("Let {name} connect to {site}?"),
        ([], sites) => format!("Let {name} connect to {} sites?", sites.len()),
        _ => format!("Let {name} do more?"),
    };
    let groups = [("Runs on this PC as you, outside the sandbox", programs), ("Connects to", sites)];
    crate::overlay::Question {
        title,
        reason: reason.to_owned(),
        groups: groups.into_iter().filter(|(_, listed)| !listed.is_empty()).collect(),
        note: format!("You can take this back on {name}'s Permissions page."),
    }
}

/// Asks the user whether `name` may have `wanted`, in Phoenix's window, or
/// in one of Windows' own where there is none to ask in: never in one that
/// looks as a plugin's does. A no when the plugin stops meanwhile.
fn ask_user(name: &str, wanted: &[String], reason: &str, active: &dyn Fn() -> bool) -> Result<bool, String> {
    if let Some(answer) = crate::overlay::ask(&question(name, wanted, reason), active) {
        return Ok(answer == crate::overlay::Answer::Allowed);
    }
    let mut body = format!("{name} asks to:\n\n");
    for entry in wanted {
        body.push_str(&format!("\u{2022} {}\n", asked_line(entry)));
    }
    if !reason.is_empty() {
        body.push_str(&format!("\nIt says: \u{201c}{reason}\u{201d}\n"));
    }
    body.push_str(&format!("\nYou can switch this off later on {name}'s Permissions page."));
    match desktop::dialog(&format!("{name} asks for more"), &body, false, &["Allow", "Don't allow"], None, active) {
        Ok(outcome) => Ok(matches!(outcome, desktop::Outcome::Button(0))),
        Err(why) => Err(format!("{why:?}")),
    }
}

/// An entry as the user is shown it.
fn asked_line(entry: &str) -> String {
    match entry.split_once(':') {
        Some(("run", program)) => format!("Run {program} on this PC, outside the sandbox, as you"),
        Some(("net", host)) => format!("Connect to {host}"),
        _ => entry.to_owned(),
    }
}

/// The plugins' data folder, where what the user decided is kept.
fn data_folder() -> Option<std::path::PathBuf> {
    super::DATA.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Has the plugins gone over again: their pages show what changed.
fn plugins_changed() {
    if let Some(signal) = super::RECONCILE.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        signal.trigger();
    }
}

pub(super) unsafe extern "C" fn desktop_ask_permission(context: *mut c_void, entries: PcStr, reason: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let (Ok(entries), Ok(reason)) = (pc_str(entries, "permissions"), pc_str(reason, "reason")) else {
            return INVALID_ARGUMENT;
        };
        let entries = entry_lines(entries);
        let reason = reason.trim();
        if entries.is_empty()
            || entries.len() > MAX_ASKED
            || reason.len() > MAX_ASK_REASON
            || reason.chars().any(char::is_control)
        {
            return INVALID_ARGUMENT;
        }
        let capabilities: Vec<String> = context.capabilities.iter().cloned().collect();
        if let Some(why) = entries.iter().find_map(|entry| grants::askable(entry, &capabilities).err()) {
            context.logger.line(&context.id, "WARN", &format!("asked for more, refused: {why}"));
            return INVALID_ARGUMENT;
        }
        // What it holds already is not asked for again.
        let holds = |entry: &str| match entry.split_once(':') {
            Some(("run", program)) => allows_run(context, program),
            Some(("net", host)) => {
                context.granted().scopes.allows_host(host) || asked_allows(context, |asked| asked.allows_host(host))
            }
            _ => false,
        };
        let wanted: Vec<String> = entries.into_iter().filter(|entry| !holds(entry)).collect();
        if wanted.is_empty() {
            return OK;
        }
        if !clicked(context) {
            context.logger.line(&context.id, "WARN", "asked for more without the user having just clicked something of its own");
            return DENIED;
        }
        let Some(data) = data_folder() else { return INVALID_STATE };
        let Some(_showing) = Showing::begin(context) else {
            return CONFLICT;
        };
        let name = called(context);
        let active = || context.generation.is_active();
        match ask_user(name, &wanted, reason, &active) {
            Ok(true) if active() => {
                if let Err(error) = grants::add(&data, &context.id, &wanted) {
                    context.logger.line(&context.id, "WARN", &format!("cannot keep what was allowed: {error}"));
                    return ERROR;
                }
                set_asked(&context.id, grants::decided(&data, &context.id).extra());
                context.logger.line(&context.id, "INFO", &format!("allowed while it ran: {}", wanted.join(", ")));
                plugins_changed();
                OK
            }
            Ok(_) => {
                context.logger.line(&context.id, "INFO", &format!("not allowed: {}", wanted.join(", ")));
                DENIED
            }
            Err(why) => {
                context.logger.line(&context.id, "WARN", &format!("cannot ask for more: {why}"));
                ERROR
            }
        }
    })
}

pub(super) unsafe extern "C" fn desktop_give_back(context: *mut c_void, entries: PcStr) -> Status {
    catch_host_status(|| {
        let (context, _guard) = match enter(context, "desktop") {
            Ok(values) => values,
            Err(status) => return status,
        };
        let Ok(entries) = pc_str(entries, "permissions") else {
            return INVALID_ARGUMENT;
        };
        let entries = entry_lines(entries);
        if entries.is_empty() || entries.len() > MAX_ASKED {
            return INVALID_ARGUMENT;
        }
        let Some(data) = data_folder() else { return INVALID_STATE };
        if let Err(error) = grants::give_back(&data, &context.id, &entries) {
            context.logger.line(&context.id, "WARN", &format!("cannot give back what was allowed: {error}"));
            return ERROR;
        }
        set_asked(&context.id, grants::decided(&data, &context.id).extra());
        context.logger.line(&context.id, "INFO", &format!("gave back: {}", entries.join(", ")));
        plugins_changed();
        OK
    })
}
