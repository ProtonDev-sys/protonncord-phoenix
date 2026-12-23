//! Inside the plugin's process: loads the plugin's DLL and gives it the
//! plugin API it expects, a table of functions, each of which asks the host
//! to do the work. The DLL is the same one that would load into the host;
//! here, the API is the only thing it can reach.

use crate::{
    link::{self, Gone, Link},
    protocol::{self, INTERFACES, host, plugin},
    wire::{Malformed, Reader, Writer},
};
use protoncord_phoenix_api::*;
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    mem::{size_of, transmute},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    slice,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicPtr, AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::GetLastError,
    System::{
        LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
            LoadLibraryExW,
        },
        Memory::SetProcessWorkingSetSizeEx,
        Threading::GetCurrentProcess,
    },
};

/// The one owner links have here: the host.
const HOST: u64 = 1;

/// The link new links are asked for on. Held only for that one short call,
/// so a thread blocked in the host never keeps another from reaching it.
static CONTROL: Mutex<Option<Link>> = Mutex::new(None);
static MODULE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static DESCRIPTOR: AtomicUsize = AtomicUsize::new(0);
static INSTANCE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

thread_local! {
    /// This thread's own link to the host, made the first time it calls.
    static OWN: RefCell<Option<Link>> = const { RefCell::new(None) };
    /// What says whether the dialog this thread is waiting on is still
    /// wanted, while it waits.
    static ACTIVE: Cell<Option<(DesktopActiveFn, usize)>> = const { Cell::new(None) };
}

fn connect() -> Result<Link, Gone> {
    let control = CONTROL.lock().unwrap_or_else(PoisonError::into_inner);
    let reply = control
        .as_ref()
        .ok_or(Gone)?
        .call(HOST, link::request(host::CONNECT), &|_, _, _| Err(Malformed))?;
    let mut reply = Reader::new(&reply);
    let (read, write) = (reply.u64()?, reply.u64()?);
    if read == 0 || write == 0 {
        return Err(Gone);
    }
    // SAFETY: the host made both handles for this link alone.
    Ok(unsafe { Link::from_handles(read, write) })
}

/// Calls the host: down the link this thread is answering the host on, so
/// the host thread waiting there does the work, or else down its own.
fn call(request: Writer) -> Result<Vec<u8>, Gone> {
    let mut request = Some(request);
    if let Some(reply) = link::if_serving(HOST, |link| {
        link.call(HOST, request.take().expect("unsent"), &serve)
    }) {
        return reply;
    }
    OWN.try_with(|own| {
        let mut own = own.try_borrow_mut().map_err(|_| Gone)?;
        if own.is_none() {
            *own = Some(connect()?);
        }
        let reply = own.as_ref().expect("connected").call(HOST, request.take().expect("unsent"), &serve);
        if reply.is_err() {
            *own = None;
        }
        reply
    })
    .unwrap_or(Err(Gone))
}

fn ask(method: u16, build: impl FnOnce(&mut Writer)) -> Result<Vec<u8>, Gone> {
    let mut request = link::request(method);
    build(&mut request);
    call(request)
}

/// A host call whose whole result is a status.
fn status(method: u16, build: impl FnOnce(&mut Writer)) -> Status {
    match ask(method, build) {
        Ok(reply) => Reader::new(&reply).i32().unwrap_or(ERROR),
        Err(Gone) => ERROR,
    }
}

/// # Safety
/// As [`PcStr::as_str`].
unsafe fn text<'a>(value: PcStr) -> Result<&'a str, Status> {
    // SAFETY: guaranteed by the caller.
    unsafe { value.as_str() }.map_err(|_| INVALID_ARGUMENT)
}

/// # Safety
/// As [`PcBytes::as_slice`].
unsafe fn bytes<'a>(value: PcBytes) -> Result<&'a [u8], Status> {
    // SAFETY: guaranteed by the caller.
    unsafe { value.as_slice() }.map_err(|_| INVALID_ARGUMENT)
}

macro_rules! check {
    ($value:expr) => {
        match $value {
            Ok(value) => value,
            Err(status) => return status,
        }
    };
}

/// A host call that fills a caller's buffer: sends how much room there is,
/// and copies back what fits.
///
/// # Safety
/// `output` must be writable for `capacity` bytes and `required` writable,
/// unless null.
unsafe fn buffered(
    method: u16,
    build: impl FnOnce(&mut Writer),
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    if required.is_null() {
        return INVALID_ARGUMENT;
    }
    let capacity = if output.is_null() { 0 } else { capacity };
    let Ok(reply) = ask(method, |request| {
        build(request);
        request.u64(capacity as u64);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(needed), Ok(data)) = (reply.i32(), reply.u64(), reply.bytes()) else {
        return ERROR;
    };
    // SAFETY: `required` was checked; `output` holds `capacity` bytes and
    // no more than that is copied.
    unsafe {
        *required = needed as usize;
        if !data.is_empty() && data.len() <= capacity {
            std::ptr::copy_nonoverlapping(data.as_ptr(), output, data.len());
        }
    }
    status
}

unsafe extern "C" fn log(_: *mut c_void, level: LogLevel, message: PcStr) {
    // SAFETY: the plugin lends the message for this call.
    let message = unsafe { message.as_str() }.unwrap_or("<invalid UTF-8 log message>");
    let _ = ask(host::LOG, |request| {
        request.i32(level.0).str(message);
    });
}

unsafe extern "C" fn data_dir(_: *mut c_void, output: *mut u8, capacity: usize, required: *mut usize) -> Status {
    // SAFETY: the plugin's buffer, as it describes it.
    unsafe { buffered(host::DATA_DIR, |_| {}, output, capacity, required) }
}

unsafe extern "C" fn get_interface(
    _: *mut c_void,
    name: PcStr,
    minimum_version: u32,
    output: *mut *const c_void,
) -> Status {
    if output.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `output` was checked; the plugin lends the name.
    unsafe {
        *output = null();
        let name = check!(text(name));
        let granted = status(host::INTERFACE, |request| {
            request.str(name).u32(minimum_version);
        });
        if granted != OK {
            return granted;
        }
        let Some(index) = INTERFACES.iter().position(|known| *known == name) else {
            return UNSUPPORTED;
        };
        *output = TABLES.table(index);
    }
    OK
}

unsafe extern "C" fn window_set_border_color(_: *mut c_void, color: u32) -> Status {
    status(host::WINDOW_SET_BORDER, |request| {
        request.u32(color);
    })
}

unsafe extern "C" fn window_reset_border_color(_: *mut c_void) -> Status {
    status(host::WINDOW_RESET_BORDER, |_| {})
}

unsafe extern "C" fn settings_publish_page(_: *mut c_void, title: PcStr, description: PcStr) -> Status {
    // SAFETY: the plugin lends both strings for this call.
    let (title, description) = unsafe { (check!(text(title)), check!(text(description))) };
    status(host::SETTINGS_PUBLISH_PAGE, |request| {
        request.str(title).str(description);
    })
}

/// # Safety
/// `items` must be readable for `count` rows, each as large as it says.
unsafe fn write_items(request: &mut Writer, items: *const SettingsItemV1, count: usize) -> Result<(), Status> {
    if (items.is_null() && count != 0) || count > u16::MAX as usize {
        return Err(INVALID_ARGUMENT);
    }
    request.u32(count as u32);
    for index in 0..count {
        // SAFETY: guaranteed by the caller; the size is read before the row.
        unsafe {
            let item = items.add(index);
            let struct_size = (&raw const (*item).struct_size).read();
            if (struct_size as usize) < size_of::<SettingsItemV1>() {
                return Err(INCOMPATIBLE_ABI);
            }
            let item = &*item;
            request
                .u32(item.kind)
                .str(text(item.id)?)
                .str(text(item.title)?)
                .str(text(item.subtitle)?)
                .str(text(item.label)?)
                .u8(item.checked);
        }
    }
    Ok(())
}

unsafe extern "C" fn settings_set_items(_: *mut c_void, items: *const SettingsItemV1, count: usize) -> Status {
    let mut request = link::request(host::SETTINGS_SET_ITEMS);
    // SAFETY: the plugin lends the rows for this call.
    check!(unsafe { write_items(&mut request, items, count) });
    call(request).map_or(ERROR, |reply| Reader::new(&reply).i32().unwrap_or(ERROR))
}

unsafe extern "C" fn settings_set_handler(_: *mut c_void, handler: Option<UiEventFn>, user: *mut c_void) -> Status {
    status(host::SETTINGS_SET_HANDLER, |request| {
        request.u64(handler.map_or(0, |handler| handler as usize as u64)).u64(user as u64);
    })
}

unsafe extern "C" fn settings_set_composer(_: *mut c_void, channel: u64, state: u32, tooltip: PcStr) -> Status {
    // SAFETY: the plugin lends the tooltip for this call.
    let tooltip = check!(unsafe { text(tooltip) });
    status(host::SETTINGS_SET_COMPOSER, |request| {
        request.u64(channel).u32(state).str(tooltip);
    })
}

unsafe extern "C" fn settings_set_composer_icon(_: *mut c_void, icon: PcStr) -> Status {
    // SAFETY: the plugin lends the name for this call.
    let icon = check!(unsafe { text(icon) });
    status(host::SETTINGS_SET_COMPOSER_ICON, |request| {
        request.str(icon);
    })
}

unsafe extern "C" fn settings_input_text(_: *mut c_void, id: PcStr, channel: u64, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the ID for this call.
    let id = check!(unsafe { text(id) });
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::SETTINGS_INPUT_TEXT, |request| {
                request.str(id).u64(channel);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn settings_set_composer_menu(
    _: *mut c_void,
    channel: u64,
    title: PcStr,
    subtitle: PcStr,
    items: *const SettingsItemV1,
    count: usize,
) -> Status {
    let mut request = link::request(host::SETTINGS_SET_COMPOSER_MENU);
    // SAFETY: the plugin lends the strings and rows for this call.
    unsafe {
        request.u64(channel).str(check!(text(title))).str(check!(text(subtitle)));
        check!(write_items(&mut request, items, count));
    }
    call(request).map_or(ERROR, |reply| Reader::new(&reply).i32().unwrap_or(ERROR))
}

/// Shows the features in a reply to the plugin's visitor, one by one, until
/// it has seen enough.
///
/// # Safety
/// `visitor` must be callable with `user`.
unsafe fn visit_features(reply: Result<Vec<u8>, Gone>, visitor: Option<FeatureVisitorFn>, user: *mut c_void) -> Status {
    let Ok(reply) = reply else { return ERROR };
    let mut reply = Reader::new(&reply);
    let read = (|| {
        let status = reply.i32()?;
        let count = reply.count(24)?;
        let mut features = Vec::with_capacity(count);
        for _ in 0..count {
            features.push((reply.u32()?, reply.u32()?, reply.u32()?, reply.str()?, reply.str()?));
        }
        Ok::<_, Malformed>((status, features))
    })();
    let Ok((status, features)) = read else { return ERROR };
    let Some(visitor) = visitor else { return status };
    for (kind, state, interface_version, name, reason) in features {
        let info = FeatureInfoV1 {
            struct_size: size_of::<FeatureInfoV1>() as u32,
            version: FEATURE_INFO_VERSION,
            kind,
            state,
            interface_version,
            reserved: 0,
            name: PcStr::from_borrowed(name),
            reason: PcStr::from_borrowed(reason),
        };
        // SAFETY: guaranteed by the caller; `info` lives for the call.
        let seen = unsafe { visitor(user, &info) };
        if seen != OK {
            return seen;
        }
    }
    status
}

unsafe extern "C" fn features_list(_: *mut c_void, visitor: Option<FeatureVisitorFn>, user: *mut c_void) -> Status {
    if visitor.is_none() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin's own visitor and the value it goes with.
    unsafe { visit_features(ask(host::FEATURES_LIST, |_| {}), visitor, user) }
}

unsafe extern "C" fn features_get(
    _: *mut c_void,
    name: PcStr,
    visitor: Option<FeatureVisitorFn>,
    user: *mut c_void,
) -> Status {
    if visitor.is_none() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the name, and its visitor goes with `user`.
    unsafe {
        let name = check!(text(name));
        visit_features(
            ask(host::FEATURES_GET, |request| {
                request.str(name);
            }),
            visitor,
            user,
        )
    }
}

/// Reads a status and an operation ID, the result of starting a task.
///
/// # Safety
/// `op` must be writable.
unsafe fn started(reply: Result<Vec<u8>, Gone>, op: *mut PcOp) -> Status {
    let Ok(reply) = reply else { return ERROR };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(id)) = (reply.i32(), reply.u64()) else {
        return ERROR;
    };
    // SAFETY: guaranteed by the caller.
    unsafe { *op = id };
    status
}

unsafe extern "C" fn tasks_spawn(
    _: *mut c_void,
    lane: u32,
    task: Option<TaskFn>,
    drop_user: Option<DropFn>,
    user: *mut c_void,
    op: *mut PcOp,
) -> Status {
    if op.is_null() {
        return INVALID_ARGUMENT;
    }
    let reply = ask(host::TASKS_SPAWN, |request| {
        request
            .u32(lane)
            .u64(task.map_or(0, |task| task as usize as u64))
            .u64(drop_user.map_or(0, |drop_user| drop_user as usize as u64))
            .u64(user as u64);
    });
    // SAFETY: `op` was checked.
    unsafe { started(reply, op) }
}

unsafe extern "C" fn tasks_timer(
    _: *mut c_void,
    spec: *const TimerSpecV1,
    task: Option<TaskFn>,
    drop_user: Option<DropFn>,
    user: *mut c_void,
    op: *mut PcOp,
) -> Status {
    if op.is_null() || spec.is_null() || !spec.is_aligned() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `spec` was checked, and its size is read before the rest.
    let spec = unsafe {
        if ((&raw const (*spec).struct_size).read() as usize) < size_of::<TimerSpecV1>() {
            return INCOMPATIBLE_ABI;
        }
        *spec
    };
    let reply = ask(host::TASKS_TIMER, |request| {
        request
            .u32(spec.version)
            .u32(spec.lane)
            .u32(spec.flags)
            .u64(spec.delay_ms)
            .u64(spec.interval_ms)
            .u64(task.map_or(0, |task| task as usize as u64))
            .u64(drop_user.map_or(0, |drop_user| drop_user as usize as u64))
            .u64(user as u64);
    });
    // SAFETY: `op` was checked.
    unsafe { started(reply, op) }
}

unsafe extern "C" fn tasks_cancel(_: *mut c_void, op: PcOp) -> Status {
    status(host::TASKS_CANCEL, |request| {
        request.u64(op);
    })
}

unsafe extern "C" fn storage_begin(_: *mut c_void, namespace: PcStr, mode: u32, handle: *mut PcHandle) -> Status {
    if handle.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the namespace; `handle` was checked.
    unsafe {
        let namespace = check!(text(namespace));
        started(
            ask(host::STORAGE_BEGIN, |request| {
                request.str(namespace).u32(mode);
            }),
            handle,
        )
    }
}

unsafe extern "C" fn storage_get(
    _: *mut c_void,
    handle: PcHandle,
    key: PcBytes,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    // SAFETY: the plugin lends the key and describes its own buffer.
    unsafe {
        let key = check!(bytes(key));
        buffered(
            host::STORAGE_GET,
            |request| {
                request.u64(handle).bytes(key);
            },
            output,
            capacity,
            required,
        )
    }
}

unsafe extern "C" fn storage_put(_: *mut c_void, handle: PcHandle, key: PcBytes, value: PcBytes) -> Status {
    // SAFETY: the plugin lends both for this call.
    let (key, value) = unsafe { (check!(bytes(key)), check!(bytes(value))) };
    status(host::STORAGE_PUT, |request| {
        request.u64(handle).bytes(key).bytes(value);
    })
}

unsafe extern "C" fn storage_delete_key(_: *mut c_void, handle: PcHandle, key: PcBytes) -> Status {
    // SAFETY: the plugin lends the key for this call.
    let key = check!(unsafe { bytes(key) });
    status(host::STORAGE_DELETE, |request| {
        request.u64(handle).bytes(key);
    })
}

unsafe extern "C" fn storage_list_prefix(
    _: *mut c_void,
    handle: PcHandle,
    prefix: PcBytes,
    visitor: Option<KeyVisitorFn>,
    user: *mut c_void,
) -> Status {
    let Some(visitor) = visitor else {
        return INVALID_ARGUMENT;
    };
    // SAFETY: the plugin lends the prefix for this call.
    let prefix = check!(unsafe { bytes(prefix) });
    let Ok(reply) = ask(host::STORAGE_LIST_PREFIX, |request| {
        request.u64(handle).bytes(prefix);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(count)) = (reply.i32(), reply.count(4)) else {
        return ERROR;
    };
    for _ in 0..count {
        let Ok(key) = reply.bytes() else { return ERROR };
        // SAFETY: the plugin's own visitor and the value it goes with.
        let seen = unsafe { visitor(user, PcBytes::from_borrowed(key)) };
        if seen != OK {
            return seen;
        }
    }
    status
}

unsafe extern "C" fn storage_commit(_: *mut c_void, handle: PcHandle) -> Status {
    status(host::STORAGE_COMMIT, |request| {
        request.u64(handle);
    })
}

unsafe extern "C" fn storage_abort(_: *mut c_void, handle: PcHandle) -> Status {
    status(host::STORAGE_ABORT, |request| {
        request.u64(handle);
    })
}

unsafe extern "C" fn secrets_protect(
    _: *mut c_void,
    purpose: PcStr,
    plaintext: PcBytes,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    // SAFETY: the plugin lends both and describes its own buffer.
    unsafe {
        let (purpose, plaintext) = (check!(text(purpose)), check!(bytes(plaintext)));
        buffered(
            host::SECRETS_PROTECT,
            |request| {
                request.str(purpose).bytes(plaintext);
            },
            output,
            capacity,
            required,
        )
    }
}

unsafe extern "C" fn secrets_unprotect(
    _: *mut c_void,
    purpose: PcStr,
    ciphertext: PcBytes,
    output: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> Status {
    // SAFETY: the plugin lends both and describes its own buffer.
    unsafe {
        let (purpose, ciphertext) = (check!(text(purpose)), check!(bytes(ciphertext)));
        buffered(
            host::SECRETS_UNPROTECT,
            |request| {
                request.str(purpose).bytes(ciphertext);
            },
            output,
            capacity,
            required,
        )
    }
}

/// Reads a status and a number, and stores the number.
///
/// # Safety
/// `output` must be writable.
unsafe fn numbered<T: TryFrom<u64>>(reply: Result<Vec<u8>, Gone>, output: *mut T) -> Status {
    let Ok(reply) = reply else { return ERROR };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(value)) = (reply.i32(), reply.u64()) else {
        return ERROR;
    };
    if let Ok(value) = T::try_from(value) {
        // SAFETY: guaranteed by the caller.
        unsafe { *output = value };
    }
    status
}

/// Reads a status and the text a host function wrote, and passes the text
/// on to the plugin's sink.
///
/// # Safety
/// `sink` must be null or a live sink.
unsafe fn written(reply: Result<Vec<u8>, Gone>, sink: *const TextSinkV1) -> Status {
    let Ok(reply) = reply else { return ERROR };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(output)) = (reply.i32(), reply.str()) else {
        return ERROR;
    };
    if !output.is_empty() {
        // SAFETY: guaranteed by the caller.
        unsafe { ((*sink).write)((*sink).context, PcStr::from_borrowed(output)) };
    }
    status
}

unsafe extern "C" fn messaging_account(_: *mut c_void, account: *mut u64) -> Status {
    if account.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `account` was checked.
    unsafe { numbered(ask(host::MESSAGING_ACCOUNT, |_| {}), account) }
}

unsafe extern "C" fn messaging_recipients(
    _: *mut c_void,
    channel: u64,
    group: *mut u8,
    ids: *mut u64,
    capacity: usize,
    required: *mut usize,
) -> Status {
    // SAFETY: the plugin's own pointers, as the call takes them.
    unsafe { members(None, channel, group, ids, capacity, required) }
}

unsafe extern "C" fn messaging_recipients_as(
    _: *mut c_void,
    account: u64,
    channel: u64,
    group: *mut u8,
    ids: *mut u64,
    capacity: usize,
    required: *mut usize,
) -> Status {
    // SAFETY: the plugin's own pointers, as the call takes them.
    unsafe { members(Some(account), channel, group, ids, capacity, required) }
}

/// Asks for a conversation's members, as `account` if one is named.
///
/// # Safety
/// Each pointer that is not null is valid for what the call writes there.
unsafe fn members(
    account: Option<u64>,
    channel: u64,
    group: *mut u8,
    ids: *mut u64,
    capacity: usize,
    required: *mut usize,
) -> Status {
    if group.is_null() || required.is_null() || (ids.is_null() && capacity != 0) {
        return INVALID_ARGUMENT;
    }
    let method = if account.is_some() { host::MESSAGING_RECIPIENTS_AS } else { host::MESSAGING_RECIPIENTS };
    let Ok(reply) = ask(method, |request| {
        if let Some(account) = account {
            request.u64(account);
        }
        request.u64(channel).u64(capacity as u64);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(is_group), Ok(needed), Ok(count)) = (reply.i32(), reply.u8(), reply.u64(), reply.count(8))
    else {
        return ERROR;
    };
    // SAFETY: the pointers were checked, and no more than `capacity` IDs
    // are written.
    unsafe {
        *group = is_group;
        *required = needed as usize;
        for index in 0..count.min(capacity) {
            let Ok(id) = reply.u64() else { return ERROR };
            *ids.add(index) = id;
        }
    }
    status
}

unsafe extern "C" fn messaging_set_protected(_: *mut c_void, account: u64, channel: u64, protected: u8) -> Status {
    status(host::MESSAGING_SET_PROTECTED, |request| {
        request.u64(account).u64(channel).u8(protected);
    })
}

unsafe extern "C" fn messaging_is_protected(_: *mut c_void, account: u64, channel: u64, protected: *mut u8) -> Status {
    if protected.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `protected` was checked.
    unsafe {
        numbered(
            ask(host::MESSAGING_IS_PROTECTED, |request| {
                request.u64(account).u64(channel);
            }),
            protected,
        )
    }
}

/// Registers a callback and the value it is called with.
fn register(method: u16, callback: Option<usize>, user: *mut c_void) -> Status {
    status(method, |request| {
        request.u64(callback.unwrap_or(0) as u64).u64(user as u64);
    })
}

unsafe extern "C" fn messaging_set_encryptor(_: *mut c_void, encrypt: Option<EncryptFn>, user: *mut c_void) -> Status {
    register(host::MESSAGING_SET_ENCRYPTOR, encrypt.map(|call| call as usize), user)
}

unsafe extern "C" fn messaging_set_decryptor(_: *mut c_void, decrypt: Option<DecryptFn>, user: *mut c_void) -> Status {
    register(host::MESSAGING_SET_DECRYPTOR, decrypt.map(|call| call as usize), user)
}

unsafe extern "C" fn messaging_set_projector(_: *mut c_void, project: Option<ProjectFn>, user: *mut c_void) -> Status {
    register(host::MESSAGING_SET_PROJECTOR, project.map(|call| call as usize), user)
}

unsafe extern "C" fn messaging_set_notification_preview(
    _: *mut c_void,
    preview: Option<NotificationPreviewFn>,
    user: *mut c_void,
) -> Status {
    register(
        host::MESSAGING_SET_NOTIFICATION_PREVIEW,
        preview.map(|call| call as usize),
        user,
    )
}

unsafe extern "C" fn messaging_set_file_sealer(_: *mut c_void, seal: Option<SealFilesFn>, user: *mut c_void) -> Status {
    register(host::MESSAGING_SET_FILE_SEALER, seal.map(|call| call as usize), user)
}

unsafe extern "C" fn messaging_set_file_preparer(
    _: *mut c_void,
    prepare: Option<SealFilesFn>,
    finish: Option<EditFn>,
    user: *mut c_void,
) -> Status {
    status(host::MESSAGING_SET_FILE_PREPARER, |request| {
        request
            .u64(prepare.map_or(0, |call| call as usize as u64))
            .u64(finish.map_or(0, |call| call as usize as u64))
            .u64(user as u64);
    })
}

unsafe extern "C" fn messaging_set_edit_sealer(_: *mut c_void, seal: Option<SealEditFn>, user: *mut c_void) -> Status {
    register(host::MESSAGING_SET_EDIT_SEALER, seal.map(|call| call as usize), user)
}

unsafe extern "C" fn messaging_set_forwarder(_: *mut c_void, forward: Option<ForwardFn>, user: *mut c_void) -> Status {
    register(host::MESSAGING_SET_FORWARDER, forward.map(|call| call as usize), user)
}

unsafe extern "C" fn messaging_set_editor(
    _: *mut c_void,
    open: Option<EditFn>,
    seal: Option<EditFn>,
    user: *mut c_void,
) -> Status {
    status(host::MESSAGING_SET_EDITOR, |request| {
        request
            .u64(open.map_or(0, |call| call as usize as u64))
            .u64(seal.map_or(0, |call| call as usize as u64))
            .u64(user as u64);
    })
}

unsafe extern "C" fn messaging_post(_: *mut c_void, channel: u64, message: PcStr) -> Status {
    // SAFETY: the plugin lends the message for this call.
    let message = check!(unsafe { text(message) });
    status(host::MESSAGING_POST, |request| {
        request.u64(channel).str(message);
    })
}

unsafe extern "C" fn messaging_post_as(_: *mut c_void, account: u64, channel: u64, message: PcStr) -> Status {
    // SAFETY: the plugin lends the message for this call.
    let message = check!(unsafe { text(message) });
    status(host::MESSAGING_POST_AS, |request| {
        request.u64(account).u64(channel).str(message);
    })
}

unsafe extern "C" fn messaging_fetch(_: *mut c_void, channel: u64, after: u64, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::MESSAGING_FETCH, |request| {
                request.u64(channel).u64(after);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn messaging_reveal(_: *mut c_void, envelope: PcStr, plaintext: PcStr) -> Status {
    // SAFETY: the plugin lends both for this call.
    let (envelope, plaintext) = unsafe { (check!(text(envelope)), check!(text(plaintext))) };
    status(host::MESSAGING_REVEAL, |request| {
        request.str(envelope).str(plaintext);
    })
}

unsafe extern "C" fn messaging_post_file(
    _: *mut c_void,
    channel: u64,
    message: PcStr,
    filename: PcStr,
    data: PcBytes,
) -> Status {
    // SAFETY: the plugin lends all three for this call.
    let (message, filename, data) = unsafe { (check!(text(message)), check!(text(filename)), check!(bytes(data))) };
    status(host::MESSAGING_POST_FILE, |request| {
        request.u64(channel).str(message).str(filename).bytes(data);
    })
}

unsafe extern "C" fn messaging_download_attachment(
    _: *mut c_void,
    channel: u64,
    attachment: u64,
    url: PcStr,
    max_bytes: usize,
    sink: *const BytesSinkV1,
) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the URL for this call.
    let url = check!(unsafe { text(url) });
    let Ok(reply) = ask(host::MESSAGING_DOWNLOAD_ATTACHMENT, |request| {
        request.u64(channel).u64(attachment).str(url).u64(max_bytes as u64);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(data)) = (reply.i32(), reply.bytes()) else {
        return ERROR;
    };
    if !data.is_empty() {
        // SAFETY: `sink` was checked.
        unsafe { ((*sink).write)((*sink).context, PcBytes::from_borrowed(data)) };
    }
    status
}

unsafe extern "C" fn messaging_channel_info(_: *mut c_void, channel: u64, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::MESSAGING_CHANNEL_INFO, |request| {
                request.u64(channel);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn messaging_channel_info_as(
    _: *mut c_void,
    account: u64,
    channel: u64,
    sink: *const TextSinkV1,
) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::MESSAGING_CHANNEL_INFO_AS, |request| {
                request.u64(account).u64(channel);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn messaging_attachments(
    _: *mut c_void,
    channel: u64,
    message: u64,
    sink: *const TextSinkV1,
) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::MESSAGING_ATTACHMENTS, |request| {
                request.u64(channel).u64(message);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn messaging_serve_media(
    _: *mut c_void,
    channel: u64,
    message: u64,
    index: usize,
    name: PcStr,
    mime: PcStr,
    data: PcBytes,
    sink: *const TextSinkV1,
) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends all three for this call; `sink` was checked.
    unsafe {
        let (name, mime, data) = (check!(text(name)), check!(text(mime)), check!(bytes(data)));
        written(
            ask(host::MESSAGING_SERVE_MEDIA, |request| {
                request.u64(channel).u64(message).u64(index as u64).str(name).str(mime).bytes(data);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn messaging_invalidate_projections(_: *mut c_void) -> Status {
    status(host::MESSAGING_INVALIDATE_PROJECTIONS, |_| {})
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn messaging_open_sealed(
    _: *mut c_void,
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
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends these for this call.
    let (url, key, nonce, aad) = unsafe { (check!(text(url)), check!(bytes(key)), check!(bytes(nonce)), check!(bytes(aad))) };
    let Ok(reply) = ask(host::MESSAGING_OPEN_SEALED, |request| {
        request
            .u64(channel)
            .u64(attachment)
            .str(url)
            .u64(size as u64)
            .bytes(key)
            .bytes(nonce)
            .bytes(aad)
            .u64(prefix as u64);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(data)) = (reply.i32(), reply.bytes()) else {
        return ERROR;
    };
    if status == OK {
        // SAFETY: `sink` was checked.
        unsafe { ((*sink).write)((*sink).context, PcBytes::from_borrowed(data)) };
    }
    status
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn messaging_serve_opened(
    _: *mut c_void,
    handle: u64,
    message: u64,
    index: usize,
    offset: usize,
    name: PcStr,
    mime: PcStr,
    sink: *const TextSinkV1,
) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends both for this call; `sink` was checked.
    unsafe {
        let (name, mime) = (check!(text(name)), check!(text(mime)));
        written(
            ask(host::MESSAGING_SERVE_OPENED, |request| {
                request.u64(handle).u64(message).u64(index as u64).u64(offset as u64).str(name).str(mime);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn messaging_discard_opened(_: *mut c_void, handle: u64) -> Status {
    status(host::MESSAGING_DISCARD_OPENED, |request| {
        request.u64(handle);
    })
}

unsafe extern "C" fn messaging_reproject(_: *mut c_void, channel: u64, message: u64) -> Status {
    status(host::MESSAGING_REPROJECT, |request| {
        request.u64(channel).u64(message);
    })
}

unsafe extern "C" fn translation_set_handler(_: *mut c_void, handler: Option<TranslateFn>, user: *mut c_void) -> Status {
    register(host::TRANSLATION_SET_HANDLER, handler.map(|call| call as usize), user)
}

unsafe extern "C" fn translation_active(_: *mut c_void, request_id: PcOp) -> Status {
    status(host::TRANSLATION_ACTIVE, |request| {
        request.u64(request_id);
    })
}

unsafe extern "C" fn translation_finish(_: *mut c_void, request_id: PcOp, translated: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let translated = check!(unsafe { text(translated) });
    status(host::TRANSLATION_FINISH, |request| {
        request.u64(request_id).str(translated);
    })
}

unsafe extern "C" fn quests_hide_bar(_: *mut c_void, hidden: u8) -> Status {
    status(host::QUESTS_HIDE_BAR, |request| {
        request.u8(hidden);
    })
}

unsafe extern "C" fn quests_account(_: *mut c_void, account: *mut u64) -> Status {
    if account.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `account` was checked.
    unsafe { numbered(ask(host::QUESTS_ACCOUNT, |_| {}), account) }
}

unsafe extern "C" fn quests_request(
    _: *mut c_void,
    account: PcId,
    method: PcStr,
    path: PcStr,
    body: PcStr,
    http_status: *mut u32,
    sink: *const TextSinkV1,
) -> Status {
    if http_status.is_null() || sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the strings; both pointers were checked.
    unsafe {
        let (method, path, body) = (check!(text(method)), check!(text(path)), check!(text(body)));
        let Ok(reply) = ask(host::QUESTS_REQUEST, |request| {
            request.u64(account).str(method).str(path).str(body);
        }) else {
            return ERROR;
        };
        let mut reply = Reader::new(&reply);
        let (Ok(status), Ok(answered), Ok(output)) = (reply.i32(), reply.u32(), reply.str()) else {
            return ERROR;
        };
        *http_status = answered;
        if !output.is_empty() {
            ((*sink).write)((*sink).context, PcStr::from_borrowed(output));
        }
        status
    }
}

unsafe extern "C" fn quests_configure(_: *mut c_void, json: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let json = check!(unsafe { text(json) });
    status(host::QUESTS_CONFIGURE, |request| {
        request.str(json);
    })
}

unsafe extern "C" fn quests_publish(_: *mut c_void, json: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let json = check!(unsafe { text(json) });
    status(host::QUESTS_PUBLISH, |request| {
        request.str(json);
    })
}

unsafe extern "C" fn quests_notify(_: *mut c_void, title: PcStr, body: PcStr, sound: PcStr, volume: u32) -> Status {
    // SAFETY: the plugin lends the strings for this call.
    let (title, body, sound) = unsafe { (check!(text(title)), check!(text(body)), check!(text(sound))) };
    status(host::QUESTS_NOTIFY, |request| {
        request.str(title).str(body).str(sound).u32(volume);
    })
}

unsafe extern "C" fn spotify_configure(_: *mut c_void, flags: u32) -> Status {
    status(host::SPOTIFY_CONFIGURE, |request| {
        request.u32(flags);
    })
}

unsafe extern "C" fn requests_set_rules(_: *mut c_void, rules: *const RequestRuleV1, count: usize) -> Status {
    if (rules.is_null() && count != 0) || count > MAX_REQUEST_RULES {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends `count` rules for this call.
    let rules = if count == 0 { &[] } else { unsafe { slice::from_raw_parts(rules, count) } };
    let mut routes = Vec::with_capacity(rules.len());
    for rule in rules {
        if (rule.struct_size as usize) < size_of::<RequestRuleV1>() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the plugin lends each route for this call.
        routes.push((rule.action, check!(unsafe { text(rule.route) })));
    }
    status(host::REQUESTS_SET_RULES, |request| {
        request.u32(routes.len() as u32);
        for (action, route) in &routes {
            request.u32(*action).str(route);
        }
    })
}

unsafe extern "C" fn client_set(_: *mut c_void, tweak: PcStr, value: PcStr) -> Status {
    // SAFETY: the plugin lends both strings for this call.
    let (tweak, value) = unsafe { (check!(text(tweak)), check!(text(value))) };
    status(host::CLIENT_SET, |request| {
        request.str(tweak).str(value);
    })
}

unsafe extern "C" fn client_clear(_: *mut c_void, tweak: PcStr) -> Status {
    // SAFETY: the plugin lends the name for this call.
    let tweak = check!(unsafe { text(tweak) });
    status(host::CLIENT_CLEAR, |request| {
        request.str(tweak);
    })
}

unsafe extern "C" fn expressions_set_rules(_: *mut c_void, rules: PcStr) -> Status {
    // SAFETY: the plugin lends the rules for this call.
    let rules = check!(unsafe { text(rules) });
    status(host::EXPRESSIONS_SET_RULES, |request| {
        request.str(rules);
    })
}

unsafe extern "C" fn expressions_react(_: *mut c_void, channel: u64, message: u64, emoji: PcStr, flags: u32) -> Status {
    // SAFETY: the plugin lends the emoji for this call.
    let emoji = check!(unsafe { text(emoji) });
    status(host::EXPRESSIONS_REACT, |request| {
        request.u64(channel).u64(message).str(emoji).u32(flags);
    })
}

unsafe extern "C" fn expressions_favorites(_: *mut c_void, kind: u32, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::EXPRESSIONS_FAVORITES, |request| {
                request.u32(kind);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn expressions_server(_: *mut c_void, guild: u64, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::EXPRESSIONS_SERVER, |request| {
                request.u64(guild);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn profiles_set_hook(_: *mut c_void, hook: Option<ProfileHookFn>, user: *mut c_void) -> Status {
    register(host::PROFILES_SET_HOOK, hook.map(|call| call as usize), user)
}

unsafe extern "C" fn profiles_get(_: *mut c_void, user: PcId, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::PROFILES_GET, |request| {
                request.u64(user);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn send_set_hook(_: *mut c_void, hook: Option<SendHookFn>, user: *mut c_void) -> Status {
    register(host::SEND_SET_HOOK, hook.map(|call| call as usize), user)
}

unsafe extern "C" fn send_insert_text(_: *mut c_void, channel: u64, text_: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let value = check!(unsafe { text(text_) });
    if value.len() > MAX_INSERT_TEXT {
        return INVALID_ARGUMENT;
    }
    status(host::SEND_INSERT_TEXT, |request| {
        request.u64(channel).str(value);
    })
}

unsafe extern "C" fn send_set_ahead(_: *mut c_void, ahead: u8) -> Status {
    status(host::SEND_SET_AHEAD, |request| {
        request.u8(ahead);
    })
}

unsafe extern "C" fn render_set_renderer(_: *mut c_void, renderer: Option<RenderFn>, user: *mut c_void) -> Status {
    register(host::RENDER_SET_RENDERER, renderer.map(|call| call as usize), user)
}

unsafe extern "C" fn render_refresh(_: *mut c_void) -> Status {
    status(host::RENDER_REFRESH, |_| {})
}

unsafe extern "C" fn theme_read(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe { written(ask(host::THEME_READ, |_| {}), sink) }
}

unsafe extern "C" fn theme_select(_: *mut c_void, theme: PcStr) -> Status {
    // SAFETY: the plugin lends the name for this call.
    let theme = check!(unsafe { text(theme) });
    status(host::THEME_SELECT, |request| {
        request.str(theme);
    })
}

unsafe extern "C" fn theme_color(_: *mut c_void, token: PcStr, rgba: *mut u32) -> Status {
    if rgba.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the token for this call.
    let token = check!(unsafe { text(token) });
    // SAFETY: `rgba` was checked.
    unsafe {
        numbered(
            ask(host::THEME_COLOR, |request| {
                request.str(token);
            }),
            rgba,
        )
    }
}

unsafe extern "C" fn theme_set_layer(_: *mut c_void, layer: PcStr) -> Status {
    // SAFETY: the plugin lends the layer for this call.
    let layer = check!(unsafe { text(layer) });
    status(host::THEME_SET_LAYER, |request| {
        request.str(layer);
    })
}

unsafe extern "C" fn actions_post(
    _: *mut c_void,
    channel: PcId,
    text: PcStr,
    reply_to: PcId,
    flags: u32,
    message: *mut PcId,
) -> Status {
    if message.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the text for this call; `message` was checked.
    let text = check!(unsafe { self::text(text) });
    unsafe {
        numbered(
            ask(host::ACTIONS_POST, |request| {
                request.u64(channel).str(text).u64(reply_to).u32(flags);
            }),
            message,
        )
    }
}

unsafe extern "C" fn actions_pin(_: *mut c_void, channel: PcId, message: PcId, action: u32, pinned: *mut u8) -> Status {
    if pinned.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `pinned` was checked.
    unsafe {
        numbered(
            ask(host::ACTIONS_PIN, |request| {
                request.u64(channel).u64(message).u32(action);
            }),
            pinned,
        )
    }
}

unsafe extern "C" fn actions_members(_: *mut c_void, channel: PcId, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the sink was checked.
    unsafe {
        written(
            ask(host::ACTIONS_MEMBERS, |request| {
                request.u64(channel);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn actions_friend_invites(_: *mut c_void, action: u32, code: PcStr, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the code for this call; the sink was checked.
    let code = check!(unsafe { text(code) });
    unsafe {
        written(
            ask(host::ACTIONS_FRIEND_INVITES, |request| {
                request.u32(action).str(code);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn actions_now_playing(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the sink was checked.
    unsafe { written(ask(host::ACTIONS_NOW_PLAYING, |_| {}), sink) }
}

unsafe extern "C" fn actions_request(
    _: *mut c_void,
    method: PcStr,
    path: PcStr,
    body: PcStr,
    http_status: *mut u32,
    sink: *const TextSinkV1,
) -> Status {
    if http_status.is_null() || sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the strings; both pointers were checked.
    unsafe {
        let (method, path, body) = (check!(text(method)), check!(text(path)), check!(text(body)));
        let Ok(reply) = ask(host::ACTIONS_REQUEST, |request| {
            request.str(method).str(path).str(body);
        }) else {
            return ERROR;
        };
        let mut reply = Reader::new(&reply);
        let (Ok(status), Ok(answered), Ok(output)) = (reply.i32(), reply.u32(), reply.str()) else {
            return ERROR;
        };
        *http_status = answered;
        if !output.is_empty() {
            ((*sink).write)((*sink).context, PcStr::from_borrowed(output));
        }
        status
    }
}

unsafe extern "C" fn audio_set_sound(_: *mut c_void, name: PcStr, contents: PcBytes) -> Status {
    // SAFETY: the plugin lends both for this call.
    let (name, contents) = unsafe { (check!(text(name)), check!(bytes(contents))) };
    if contents.len() > MAX_SOUND_BYTES {
        return INVALID_ARGUMENT;
    }
    status(host::AUDIO_SET_SOUND, |request| {
        request.str(name).bytes(contents);
    })
}

unsafe extern "C" fn audio_use_sound(_: *mut c_void, name: PcStr, other: PcStr) -> Status {
    // SAFETY: the plugin lends both for this call.
    let (name, other) = unsafe { (check!(text(name)), check!(text(other))) };
    status(host::AUDIO_USE_SOUND, |request| {
        request.str(name).str(other);
    })
}

unsafe extern "C" fn uploads_set_hook(_: *mut c_void, hook: Option<UploadHookFn>, user: *mut c_void) -> Status {
    register(host::UPLOADS_SET_HOOK, hook.map(|call| call as usize), user)
}

unsafe extern "C" fn audio_choose_file(_: *mut c_void, name: *const TextSinkV1, contents: *const BytesSinkV1) -> Status {
    if name.is_null() || contents.is_null() {
        return INVALID_ARGUMENT;
    }
    let Ok(reply) = ask(host::AUDIO_CHOOSE_FILE, |_| {}) else { return ERROR };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(chosen), Ok(file)) = (reply.i32(), reply.str(), reply.bytes()) else {
        return ERROR;
    };
    if status == OK {
        // SAFETY: both sinks were checked; the plugin keeps them alive for
        // this call.
        unsafe {
            ((*name).write)((*name).context, PcStr::from_borrowed(chosen));
            ((*contents).write)((*contents).context, PcBytes::from_borrowed(file));
        }
    }
    status
}

unsafe extern "C" fn lists_set_channel_namer(_: *mut c_void, namer: Option<ChannelNameFn>, user: *mut c_void) -> Status {
    register(host::LISTS_SET_CHANNEL_NAMER, namer.map(|call| call as usize), user)
}

unsafe extern "C" fn lists_refresh(_: *mut c_void) -> Status {
    status(host::LISTS_REFRESH, |_| {})
}

/// Sends two texts the plugin lends; a text that is not UTF-8 is refused.
fn two_texts(method: u16, first: PcStr, second: PcStr) -> Status {
    // SAFETY: the plugin lends both texts for this call.
    let (first, second) = (check!(unsafe { text(first) }), check!(unsafe { text(second) }));
    status(method, |request| {
        request.str(first).str(second);
    })
}

unsafe extern "C" fn overlay_show(_: *mut c_void, surface: PcStr, placement: PcStr) -> Status {
    two_texts(host::OVERLAY_SHOW, surface, placement)
}

unsafe extern "C" fn overlay_draw(_: *mut c_void, surface: PcStr, drawing: PcStr) -> Status {
    two_texts(host::OVERLAY_DRAW, surface, drawing)
}

unsafe extern "C" fn overlay_hide(_: *mut c_void, surface: PcStr) -> Status {
    // SAFETY: the plugin lends the name for this call.
    let surface = check!(unsafe { text(surface) });
    status(host::OVERLAY_HIDE, |request| {
        request.str(surface);
    })
}

unsafe extern "C" fn overlay_add_image(_: *mut c_void, image: PcBytes, width: u32, height: u32, id: *mut u32) -> Status {
    if id.is_null() || !id.is_aligned() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the image for this call.
    let image = check!(unsafe { bytes(image) });
    if image.len() > MAX_OVERLAY_IMAGE_BYTES {
        return INVALID_ARGUMENT;
    }
    let Ok(reply) = ask(host::OVERLAY_ADD_IMAGE, |request| {
        request.u32(width).u32(height).bytes(image);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(added)) = (reply.i32(), reply.u32()) else { return ERROR };
    // SAFETY: checked above; the plugin lends it for the call.
    unsafe { *id = if status == OK { added } else { 0 } };
    status
}

unsafe extern "C" fn overlay_remove_image(_: *mut c_void, id: u32) -> Status {
    status(host::OVERLAY_REMOVE_IMAGE, |request| {
        request.u32(id);
    })
}

unsafe extern "C" fn overlay_set_handler(_: *mut c_void, handler: Option<OverlayEventFn>, user: *mut c_void) -> Status {
    register(host::OVERLAY_SET_HANDLER, handler.map(|call| call as usize), user)
}

unsafe extern "C" fn overlay_window(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe { written(ask(host::OVERLAY_WINDOW, |_| {}), sink) }
}

unsafe extern "C" fn shortcuts_set(_: *mut c_void, json: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let json = check!(unsafe { text(json) });
    status(host::SHORTCUTS_SET, |request| {
        request.str(json);
    })
}

unsafe extern "C" fn shortcuts_set_handler(_: *mut c_void, handler: Option<ShortcutFn>, user: *mut c_void) -> Status {
    register(host::SHORTCUTS_SET_HANDLER, handler.map(|call| call as usize), user)
}

unsafe extern "C" fn account_sessions(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the sink was checked.
    unsafe { written(ask(host::ACCOUNT_SESSIONS, |_| {}), sink) }
}

unsafe extern "C" fn commands_set(
    _: *mut c_void,
    commands: *const CommandV1,
    count: usize,
    run: Option<CommandFn>,
    user: *mut c_void,
) -> Status {
    if (commands.is_null() && count != 0) || count > MAX_COMMANDS {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends `count` commands, and what they point to,
    // for this call; each one's size is read before the rest.
    let commands = if count == 0 { &[] } else { unsafe { slice::from_raw_parts(commands, count) } };
    let mut described = Vec::with_capacity(commands.len());
    for command in commands {
        if (command.struct_size as usize) < size_of::<CommandV1>()
            || (command.options.is_null() && command.option_count != 0)
            || command.option_count > MAX_COMMAND_OPTIONS
        {
            return INVALID_ARGUMENT;
        }
        let options = if command.option_count == 0 {
            &[]
        } else {
            // SAFETY: as above.
            unsafe { slice::from_raw_parts(command.options, command.option_count) }
        };
        let mut kept = Vec::with_capacity(options.len());
        for option in options {
            if (option.struct_size as usize) < size_of::<CommandOptionV1>() {
                return INVALID_ARGUMENT;
            }
            // SAFETY: as above.
            kept.push((option.kind, option.required, unsafe { (check!(text(option.name)), check!(text(option.description))) }));
        }
        // SAFETY: as above.
        described.push((unsafe { (check!(text(command.name)), check!(text(command.description))) }, kept));
    }
    status(host::COMMANDS_SET, |request| {
        request.u64(run.map_or(0, |call| call as usize as u64)).u64(user as u64);
        request.u32(described.len() as u32);
        for ((name, description), options) in &described {
            request.str(name).str(description).u32(options.len() as u32);
            for (kind, required, (name, description)) in options {
                request.u8(*kind).u8(*required).str(name).str(description);
            }
        }
    })
}

unsafe extern "C" fn header_set_decorator(_: *mut c_void, decorator: Option<HeaderFn>, user: *mut c_void) -> Status {
    register(host::HEADER_SET_DECORATOR, decorator.map(|call| call as usize), user)
}

unsafe extern "C" fn header_refresh(_: *mut c_void) -> Status {
    status(host::HEADER_REFRESH, |_| {})
}

unsafe extern "C" fn member_list_set_decorator(_: *mut c_void, decorator: Option<MemberListFn>, user: *mut c_void) -> Status {
    register(host::MEMBER_LIST_SET_DECORATOR, decorator.map(|call| call as usize), user)
}

unsafe extern "C" fn member_list_refresh(_: *mut c_void) -> Status {
    status(host::MEMBER_LIST_REFRESH, |_| {})
}

unsafe extern "C" fn navigation_current(_: *mut c_void, channel: *mut u64) -> Status {
    if channel.is_null() || !channel.is_aligned() {
        return INVALID_ARGUMENT;
    }
    let Ok(reply) = ask(host::NAVIGATION_CURRENT, |_| {}) else { return ERROR };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(open)) = (reply.i32(), reply.u64()) else { return ERROR };
    // SAFETY: checked above; the plugin lends it for the call.
    unsafe { *channel = if status == OK { open } else { 0 } };
    status
}

unsafe extern "C" fn navigation_watch(_: *mut c_void, handler: Option<NavigationFn>, user: *mut c_void) -> Status {
    register(host::NAVIGATION_WATCH, handler.map(|call| call as usize), user)
}

unsafe extern "C" fn navigation_set_start_channel(_: *mut c_void, channel: u64) -> Status {
    status(host::NAVIGATION_SET_START_CHANNEL, |request| {
        request.u64(channel);
    })
}

unsafe extern "C" fn presence_set_hook(_: *mut c_void, hook: Option<PresenceHookFn>, user: *mut c_void) -> Status {
    register(host::PRESENCE_SET_HOOK, hook.map(|call| call as usize), user)
}

unsafe extern "C" fn presence_refresh(_: *mut c_void) -> Status {
    status(host::PRESENCE_REFRESH, |_| {})
}

unsafe extern "C" fn presence_get(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe { written(ask(host::PRESENCE_GET, |_| {}), sink) }
}

unsafe extern "C" fn sound_play(_: *mut c_void, clip: PcBytes, volume: u32, flags: u32) -> Status {
    // SAFETY: the plugin lends the clip for this call.
    let clip = check!(unsafe { bytes(clip) });
    if clip.len() > MAX_SOUND_BYTES {
        return INVALID_ARGUMENT;
    }
    status(host::SOUND_PLAY, |request| {
        request.u32(volume).u32(flags).bytes(clip);
    })
}

unsafe extern "C" fn sound_stop(_: *mut c_void) -> Status {
    status(host::SOUND_STOP, |_| {})
}

unsafe extern "C" fn sound_add_key_sound(_: *mut c_void, kind: u32, clip: PcBytes, volume: u32) -> Status {
    // SAFETY: the plugin lends the clip for this call.
    let clip = check!(unsafe { bytes(clip) });
    if clip.len() > MAX_SOUND_BYTES {
        return INVALID_ARGUMENT;
    }
    status(host::SOUND_ADD_KEY_SOUND, |request| {
        request.u32(kind).u32(volume).bytes(clip);
    })
}

unsafe extern "C" fn sound_clear_key_sounds(_: *mut c_void) -> Status {
    status(host::SOUND_CLEAR_KEY_SOUNDS, |_| {})
}

unsafe extern "C" fn channels_guild(_: *mut c_void, guild: PcId, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::CHANNELS_GUILD, |request| {
                request.u64(guild);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn channels_member(_: *mut c_void, guild: PcId, user: PcId, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::CHANNELS_MEMBER, |request| {
                request.u64(guild).u64(user);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn channels_guilds(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe { written(ask(host::CHANNELS_GUILDS, |_| {}), sink) }
}

unsafe extern "C" fn channels_channel(_: *mut c_void, channel: PcId, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::CHANNELS_CHANNEL, |request| {
                request.u64(channel);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn chat_edit_message(_: *mut c_void, channel: u64, message: u64, edit: PcStr) -> Status {
    // SAFETY: the plugin lends the edit for this call.
    let edit = check!(unsafe { text(edit) });
    status(host::CHAT_EDIT_MESSAGE, |request| {
        request.u64(channel).u64(message).str(edit);
    })
}

unsafe extern "C" fn chat_jump(_: *mut c_void, channel: u64, message: u64) -> Status {
    status(host::CHAT_JUMP, |request| {
        request.u64(channel).u64(message);
    })
}

unsafe extern "C" fn chat_history(_: *mut c_void, channel: u64, query: PcStr, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the query for this call.
    let query = check!(unsafe { text(query) });
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::CHAT_HISTORY, |request| {
                request.u64(channel).str(query);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn chat_search(_: *mut c_void, channel: u64, query: PcStr, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the query for this call.
    let query = check!(unsafe { text(query) });
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::CHAT_SEARCH, |request| {
                request.u64(channel).str(query);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn chat_show_local(_: *mut c_void, channel: u64, local: PcStr, message: *mut u64) -> Status {
    if message.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the text for this call; `message` was checked.
    let local = check!(unsafe { text(local) });
    unsafe {
        numbered(
            ask(host::CHAT_SHOW_LOCAL, |request| {
                request.u64(channel).str(local);
            }),
            message,
        )
    }
}

unsafe extern "C" fn chat_update_local(_: *mut c_void, channel: u64, message: u64, local: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let local = check!(unsafe { text(local) });
    status(host::CHAT_UPDATE_LOCAL, |request| {
        request.u64(channel).u64(message).str(local);
    })
}

unsafe extern "C" fn chat_hide_local(_: *mut c_void, channel: u64, message: u64) -> Status {
    status(host::CHAT_HIDE_LOCAL, |request| {
        request.u64(channel).u64(message);
    })
}

unsafe extern "C" fn requests_set_flags(_: *mut c_void, flags: u32) -> Status {
    status(host::REQUESTS_SET_FLAGS, |request| {
        request.u32(flags);
    })
}

unsafe extern "C" fn events_subscribe(_: *mut c_void, kinds: u64, handler: Option<EventFn>, user: *mut c_void) -> Status {
    status(host::EVENTS_SUBSCRIBE, |request| {
        request.u64(kinds).u64(handler.map_or(0, |call| call as usize as u64)).u64(user as u64);
    })
}

unsafe extern "C" fn events_notify(_: *mut c_void, title: PcStr, body: PcStr, sound: PcStr, volume: u32) -> Status {
    // SAFETY: the plugin lends the texts for this call.
    let (title, body, sound) = (check!(unsafe { text(title) }), check!(unsafe { text(body) }), check!(unsafe { text(sound) }));
    status(host::EVENTS_NOTIFY, |request| {
        request.str(title).str(body).str(sound).u32(volume);
    })
}

unsafe extern "C" fn events_set_notification_rules(_: *mut c_void, rules: PcStr) -> Status {
    // SAFETY: the plugin lends the rules for this call.
    let rules = check!(unsafe { text(rules) });
    status(host::EVENTS_SET_NOTIFICATION_RULES, |request| {
        request.str(rules);
    })
}

unsafe extern "C" fn events_lookup(_: *mut c_void, kind: u32, id: PcId, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::EVENTS_LOOKUP, |request| {
                request.u32(kind).u64(id);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn events_list(_: *mut c_void, kind: u32, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe {
        written(
            ask(host::EVENTS_LIST, |request| {
                request.u32(kind);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn blocked_messages_configure(_: *mut c_void, flags: u32, users: *const PcId, count: usize) -> Status {
    if (users.is_null() && count != 0) || count > u16::MAX as usize {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends `count` IDs for this call.
    let users = if count == 0 { &[] } else { unsafe { slice::from_raw_parts(users, count) } };
    status(host::BLOCKED_MESSAGES_CONFIGURE, |request| {
        request.u32(flags).u32(users.len() as u32);
        for &user in users {
            request.u64(user);
        }
    })
}

/// A structure the plugin lends, if it is at least the size this ABI gives it.
///
/// # Safety
/// A non-null `pointer` must be readable for the size its first field gives.
unsafe fn lent<'a, T>(pointer: *const T) -> Result<&'a T, Status> {
    if pointer.is_null() || !pointer.is_aligned() {
        return Err(INVALID_ARGUMENT);
    }
    // SAFETY: every such structure starts with its own size, and is as
    // large as it says.
    unsafe {
        if (pointer.cast::<u32>().read() as usize) < size_of::<T>() {
            return Err(INVALID_ARGUMENT);
        }
        Ok(&*pointer)
    }
}

unsafe extern "C" fn net_request(
    _: *mut c_void,
    request: *const NetRequestV1,
    http_status: *mut u32,
    sink: *const BytesSinkV1,
) -> Status {
    if http_status.is_null() || sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the request; both pointers were checked.
    unsafe {
        let request = check!(lent(request));
        let (method, url, headers, body) =
            (check!(text(request.method)), check!(text(request.url)), check!(text(request.headers)), check!(bytes(request.body)));
        let Ok(reply) = ask(host::NET_REQUEST, |call| {
            call.u32(request.timeout_ms).u64(request.max_response).str(method).str(url).str(headers).bytes(body);
        }) else {
            return ERROR;
        };
        let mut reply = Reader::new(&reply);
        let (Ok(status), Ok(answered), Ok(output)) = (reply.i32(), reply.u32(), reply.bytes()) else {
            return ERROR;
        };
        if status == OK {
            *http_status = answered;
            ((*sink).write)((*sink).context, PcBytes::from_borrowed(output));
        }
        status
    }
}

/// Reads a status and the bytes a host function wrote, and passes the bytes
/// on to the plugin's sink.
///
/// # Safety
/// `sink` must be a live sink.
unsafe fn written_bytes(reply: Result<Vec<u8>, Gone>, sink: *const BytesSinkV1) -> Status {
    let Ok(reply) = reply else { return ERROR };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(output)) = (reply.i32(), reply.bytes()) else {
        return ERROR;
    };
    if status == OK {
        // SAFETY: guaranteed by the caller.
        unsafe { ((*sink).write)((*sink).context, PcBytes::from_borrowed(output)) };
    }
    status
}

unsafe extern "C" fn desktop_clipboard_text(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: `sink` was checked.
    unsafe { written(ask(host::DESKTOP_CLIPBOARD_TEXT, |_| {}), sink) }
}

unsafe extern "C" fn desktop_set_clipboard_text(_: *mut c_void, text_: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let value = check!(unsafe { text(text_) });
    if value.len() > MAX_CLIPBOARD_TEXT {
        return INVALID_ARGUMENT;
    }
    status(host::DESKTOP_SET_CLIPBOARD_TEXT, |request| {
        request.str(value);
    })
}

unsafe extern "C" fn desktop_open_link(_: *mut c_void, url_: PcStr) -> Status {
    // SAFETY: the plugin lends the link for this call.
    let value = check!(unsafe { text(url_) });
    if value.len() > MAX_LINK {
        return INVALID_ARGUMENT;
    }
    status(host::DESKTOP_OPEN_LINK, |request| {
        request.str(value);
    })
}

unsafe extern "C" fn desktop_run(
    _: *mut c_void,
    request: *const RunRequestV1,
    exit_code: *mut i32,
    output: *const BytesSinkV1,
    errors: *const BytesSinkV1,
) -> Status {
    if exit_code.is_null() || output.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the request and its sinks for this call; the
    // pointers that must be there were checked.
    unsafe {
        // A plugin built before `environment` lends a shorter request.
        let Some(request) = RunRequestV1::lent(request) else {
            return INVALID_ARGUMENT;
        };
        let (program, arguments, input, environment, output_file) = (
            check!(text(request.program)),
            check!(text(request.arguments)),
            check!(bytes(request.input)),
            check!(text(request.environment)),
            check!(text(request.output_file)),
        );
        if arguments.len() > MAX_RUN_ARGUMENTS || environment.len() > MAX_RUN_ENVIRONMENT {
            return INVALID_ARGUMENT;
        }
        let Ok(reply) = ask(host::DESKTOP_RUN, |call| {
            call.u32(request.timeout_ms).u64(request.max_output).str(program).str(arguments).bytes(input).str(environment);
            call.str(output_file);
        }) else {
            return ERROR;
        };
        let mut reply = Reader::new(&reply);
        let (Ok(status), Ok(code), Ok(printed), Ok(failed)) = (reply.i32(), reply.i32(), reply.bytes(), reply.bytes()) else {
            return ERROR;
        };
        if status == OK {
            *exit_code = code;
            ((*output).write)((*output).context, PcBytes::from_borrowed(printed));
            if !errors.is_null() {
                ((*errors).write)((*errors).context, PcBytes::from_borrowed(failed));
            }
        }
        status
    }
}

unsafe extern "C" fn desktop_start(_: *mut c_void, request: *const RunRequestV1, handle: *mut u64) -> Status {
    if handle.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the request for this call; `handle` was
    // checked.
    unsafe {
        let Some(request) = RunRequestV1::lent(request) else {
            return INVALID_ARGUMENT;
        };
        let (program, arguments, input, environment) = (
            check!(text(request.program)),
            check!(text(request.arguments)),
            check!(bytes(request.input)),
            check!(text(request.environment)),
        );
        if arguments.len() > MAX_RUN_ARGUMENTS || environment.len() > MAX_RUN_ENVIRONMENT || input.len() > MAX_PROCESS_WRITE {
            return INVALID_ARGUMENT;
        }
        numbered(
            ask(host::DESKTOP_START, |call| {
                call.str(program).str(arguments).bytes(input).str(environment);
            }),
            handle,
        )
    }
}

unsafe extern "C" fn desktop_write(_: *mut c_void, handle: u64, data: PcBytes) -> Status {
    // SAFETY: the plugin lends the bytes for this call.
    let data = check!(unsafe { bytes(data) });
    if data.len() > MAX_PROCESS_WRITE {
        return INVALID_ARGUMENT;
    }
    status(host::DESKTOP_WRITE, |call| {
        call.u64(handle).bytes(data);
    })
}

unsafe extern "C" fn desktop_read(_: *mut c_void, handle: u64, timeout_ms: u32, sink: *const BytesSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    let Ok(reply) = ask(host::DESKTOP_READ, |call| {
        call.u64(handle).u32(timeout_ms);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(printed)) = (reply.i32(), reply.bytes()) else {
        return ERROR;
    };
    if status == OK && !printed.is_empty() {
        // SAFETY: the plugin lends a live sink for this call.
        unsafe { ((*sink).write)((*sink).context, PcBytes::from_borrowed(printed)) };
    }
    status
}

unsafe extern "C" fn desktop_end(_: *mut c_void, handle: u64) -> Status {
    status(host::DESKTOP_END, |call| {
        call.u64(handle);
    })
}

unsafe extern "C" fn desktop_ask_permission(_: *mut c_void, entries: PcStr, reason: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let (entries, reason) = unsafe { (check!(text(entries)), check!(text(reason))) };
    if entries.len() > MAX_ASKED * 300 || reason.len() > MAX_ASK_REASON {
        return INVALID_ARGUMENT;
    }
    status(host::DESKTOP_ASK_PERMISSION, |call| {
        call.str(entries).str(reason);
    })
}

unsafe extern "C" fn desktop_give_back(_: *mut c_void, entries: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let entries = check!(unsafe { text(entries) });
    if entries.len() > MAX_ASKED * 300 {
        return INVALID_ARGUMENT;
    }
    status(host::DESKTOP_GIVE_BACK, |call| {
        call.str(entries);
    })
}

unsafe extern "C" fn composer_set_handler(_: *mut c_void, handler: Option<ComposerEventFn>, user: *mut c_void) -> Status {
    register(host::COMPOSER_SET_HANDLER, handler.map(|call| call as usize), user)
}

unsafe extern "C" fn composer_set_keys(_: *mut c_void, json: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let json = check!(unsafe { text(json) });
    if json.len() > MAX_COMPOSER_KEYS_JSON {
        return INVALID_ARGUMENT;
    }
    status(host::COMPOSER_SET_KEYS, |request| {
        request.str(json);
    })
}

unsafe extern "C" fn composer_edit(_: *mut c_void, json: PcStr) -> Status {
    // SAFETY: the plugin lends the text for this call.
    let json = check!(unsafe { text(json) });
    if json.len() > MAX_COMPOSER_EDIT {
        return INVALID_ARGUMENT;
    }
    status(host::COMPOSER_EDIT, |request| {
        request.str(json);
    })
}

unsafe extern "C" fn composer_read(_: *mut c_void, sink: *const TextSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the sink was checked.
    unsafe { written(ask(host::COMPOSER_READ, |_| {}), sink) }
}

unsafe extern "C" fn menus_set_items(_: *mut c_void, items: *const MenuItemV1, count: usize) -> Status {
    if (items.is_null() && count != 0) || count > MAX_MENU_ITEMS {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends `count` items for this call.
    let items = if count == 0 { &[] } else { unsafe { slice::from_raw_parts(items, count) } };
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        if (item.struct_size as usize) < size_of::<MenuItemV1>() {
            return INVALID_ARGUMENT;
        }
        // SAFETY: the plugin lends each item's text for this call.
        let (id, label) = (check!(unsafe { text(item.id) }), check!(unsafe { text(item.label) }));
        parsed.push((item.menu, item.flags, item.icon, id, label));
    }
    status(host::MENUS_SET_ITEMS, |request| {
        request.u32(parsed.len() as u32);
        for (menu, flags, icon, id, label) in &parsed {
            request.u32(*menu).u32(*flags).u32(*icon).str(id).str(label);
        }
    })
}

unsafe extern "C" fn menus_set_handler(_: *mut c_void, handler: Option<MenuClickFn>, user: *mut c_void) -> Status {
    register(host::MENUS_SET_HANDLER, handler.map(|call| call as usize), user)
}

unsafe extern "C" fn desktop_edit_file(_: *mut c_void, name: PcStr) -> Status {
    // SAFETY: the plugin lends the name for this call.
    let name = check!(unsafe { text(name) });
    status(host::DESKTOP_EDIT_FILE, |request| {
        request.str(name);
    })
}

/// Makes `active` what the host's questions on this thread are answered
/// with, until dropped.
struct Asked(Option<(DesktopActiveFn, usize)>);

impl Asked {
    fn by(active: Option<DesktopActiveFn>, user: *mut c_void) -> Self {
        Self(ACTIVE.replace(active.map(|active| (active, user as usize))))
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        ACTIVE.set(self.0);
    }
}

unsafe extern "C" fn desktop_show(_: *mut c_void, dialog: *const DesktopDialogV1, outcome: *mut u32) -> Status {
    if outcome.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the dialog; `outcome` was checked.
    unsafe {
        let dialog = check!(lent(dialog));
        let (title, body, buttons, image) =
            (check!(text(dialog.title)), check!(text(dialog.body)), check!(text(dialog.buttons)), check!(bytes(dialog.image)));
        let _asked = Asked::by(dialog.active, dialog.user);
        numbered(
            ask(host::DESKTOP_SHOW, |request| {
                request.u32(dialog.flags).str(title).str(body).str(buttons).bytes(image).u8(u8::from(dialog.active.is_some()));
            }),
            outcome,
        )
    }
}

unsafe extern "C" fn desktop_ask(
    _: *mut c_void,
    title: PcStr,
    accept: PcStr,
    active: Option<DesktopActiveFn>,
    user: *mut c_void,
    sink: *const TextSinkV1,
) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the strings; `sink` was checked.
    unsafe {
        let (title, accept) = (check!(text(title)), check!(text(accept)));
        let _asked = Asked::by(active, user);
        written(
            ask(host::DESKTOP_ASK, |request| {
                request.str(title).str(accept).u8(u8::from(active.is_some()));
            }),
            sink,
        )
    }
}

unsafe extern "C" fn desktop_save_file(_: *mut c_void, name: PcStr, contents: PcBytes) -> Status {
    // SAFETY: the plugin lends both for this call.
    let (name, contents) = unsafe { (check!(text(name)), check!(bytes(contents))) };
    status(host::DESKTOP_SAVE_FILE, |request| {
        request.str(name).bytes(contents);
    })
}

unsafe extern "C" fn desktop_read_file(_: *mut c_void, path: PcStr, max: u64, sink: *const BytesSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the path; `sink` was checked.
    unsafe {
        let path = check!(text(path));
        written_bytes(
            ask(host::DESKTOP_READ_FILE, |request| {
                request.str(path).u64(max);
            }),
            sink,
        )
    }
}

/// `protect` and `unprotect`: the host has Windows do it, which will not
/// for a program in here.
unsafe fn desktop_windows(method: u16, data: PcBytes, entropy: PcBytes, sink: *const BytesSinkV1) -> Status {
    if sink.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends both for this call; `sink` was checked.
    unsafe {
        let (data, entropy) = (check!(bytes(data)), check!(bytes(entropy)));
        written_bytes(
            ask(method, |request| {
                request.bytes(data).bytes(entropy);
            }),
            sink,
        )
    }
}

unsafe extern "C" fn desktop_protect(_: *mut c_void, data: PcBytes, entropy: PcBytes, sink: *const BytesSinkV1) -> Status {
    // SAFETY: as the caller's.
    unsafe { desktop_windows(host::DESKTOP_PROTECT, data, entropy, sink) }
}

unsafe extern "C" fn desktop_unprotect(_: *mut c_void, data: PcBytes, entropy: PcBytes, sink: *const BytesSinkV1) -> Status {
    // SAFETY: as the caller's.
    unsafe { desktop_windows(host::DESKTOP_UNPROTECT, data, entropy, sink) }
}

unsafe extern "C" fn devices_security_key(
    _: *mut c_void,
    request: *const SecurityKeyRequestV1,
    result: *const SecurityKeyResultV1,
) -> Status {
    // SAFETY: the plugin lends both for this call.
    unsafe {
        let (request, result) = (check!(lent(request)), check!(lent(result)));
        let (relying_party, client_data, credential, salt) = (
            check!(text(request.relying_party)),
            check!(text(request.client_data)),
            check!(bytes(request.credential)),
            check!(bytes(request.hmac_salt)),
        );
        let Ok(mut reply) = ask(host::DEVICES_SECURITY_KEY, |call| {
            call.u32(request.flags).u32(request.timeout_ms).u32(request.attachment).u32(request.user_verification);
            call.str(relying_party).str(client_data).bytes(credential).bytes(salt);
        }) else {
            return ERROR;
        };
        let status = {
            let mut reply = Reader::new(&reply);
            let Ok(status) = reply.i32() else { return ERROR };
            if status == OK {
                for sink in [&result.authenticator_data, &result.signature, &result.credential, &result.secret] {
                    let Ok(part) = reply.bytes() else { return ERROR };
                    (sink.write)(sink.context, PcBytes::from_borrowed(part));
                }
            }
            status
        };
        // It carried a secret.
        for byte in &mut reply {
            std::ptr::write_volatile(byte, 0);
        }
        status
    }
}

/// Stores Windows' error for a USB call, if the plugin wants it.
///
/// # Safety
/// `os_error` must be null or writable.
unsafe fn os_error_to(os_error: *mut u32, code: u32) {
    if !os_error.is_null() {
        // SAFETY: guaranteed by the caller.
        unsafe { *os_error = code };
    }
}

unsafe extern "C" fn devices_usb_open(
    _: *mut c_void,
    device: *const UsbDeviceV1,
    handle: *mut PcHandle,
    os_error: *mut u32,
) -> Status {
    if handle.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the device; `handle` was checked.
    unsafe {
        *handle = INVALID_HANDLE;
        let device = check!(lent(device));
        let Ok(reply) = ask(host::DEVICES_USB_OPEN, |call| {
            call.u16(device.vendor).u16(device.product).bytes(&device.interface_guid).u8(device.interface);
        }) else {
            return ERROR;
        };
        let mut reply = Reader::new(&reply);
        let (Ok(status), Ok(opened), Ok(code)) = (reply.i32(), reply.u64(), reply.u32()) else {
            return ERROR;
        };
        if status == OK {
            *handle = opened;
        }
        os_error_to(os_error, code);
        status
    }
}

unsafe extern "C" fn devices_usb_describe(
    _: *mut c_void,
    handle: PcHandle,
    interface: *mut UsbInterfaceV1,
    os_error: *mut u32,
) -> Status {
    // SAFETY: the plugin lends the structure to be filled.
    unsafe {
        check!(lent(interface.cast_const()));
        let Ok(reply) = ask(host::DEVICES_USB_DESCRIBE, |call| {
            call.u64(handle);
        }) else {
            return ERROR;
        };
        let mut reply = Reader::new(&reply);
        let (Ok(status), Ok(code), Ok(class), Ok(subclass), Ok(protocol), Ok(count)) =
            (reply.i32(), reply.u32(), reply.u8(), reply.u8(), reply.u8(), reply.u8())
        else {
            return ERROR;
        };
        os_error_to(os_error, code);
        if status != OK {
            return status;
        }
        let mut endpoints = [UsbEndpointV1::default(); USB_MAX_ENDPOINTS];
        for slot in endpoints.iter_mut().take(count as usize) {
            let (Ok(address), Ok(kind), Ok(max_packet)) = (reply.u8(), reply.u8(), reply.u16()) else {
                return ERROR;
            };
            *slot = UsbEndpointV1 { address, kind, max_packet };
        }
        (&raw mut (*interface).class).write(class);
        (&raw mut (*interface).subclass).write(subclass);
        (&raw mut (*interface).protocol).write(protocol);
        (&raw mut (*interface).endpoint_count).write(count.min(USB_MAX_ENDPOINTS as u8));
        (&raw mut (*interface).endpoints).write(endpoints);
        OK
    }
}

unsafe extern "C" fn devices_usb_write(
    _: *mut c_void,
    handle: PcHandle,
    endpoint: u8,
    timeout_ms: u32,
    data: PcBytes,
    sent: *mut u32,
    os_error: *mut u32,
) -> Status {
    if sent.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the plugin lends the bytes; `sent` was checked.
    unsafe {
        let data = check!(bytes(data));
        let Ok(reply) = ask(host::DEVICES_USB_WRITE, |call| {
            call.u64(handle).u8(endpoint).u32(timeout_ms).bytes(data);
        }) else {
            return ERROR;
        };
        let mut reply = Reader::new(&reply);
        let (Ok(status), Ok(count), Ok(code)) = (reply.i32(), reply.u32(), reply.u32()) else {
            return ERROR;
        };
        *sent = count;
        os_error_to(os_error, code);
        status
    }
}

unsafe extern "C" fn devices_usb_read(
    _: *mut c_void,
    handle: PcHandle,
    endpoint: u8,
    timeout_ms: u32,
    buffer: *mut u8,
    capacity: u32,
    received: *mut u32,
    os_error: *mut u32,
) -> Status {
    if buffer.is_null() || received.is_null() {
        return INVALID_ARGUMENT;
    }
    let Ok(reply) = ask(host::DEVICES_USB_READ, |call| {
        call.u64(handle).u8(endpoint).u32(timeout_ms).u32(capacity);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(code), Ok(data)) = (reply.i32(), reply.u32(), reply.bytes()) else {
        return ERROR;
    };
    if data.len() > capacity as usize {
        return ERROR;
    }
    // SAFETY: the plugin's buffer holds `capacity` bytes, and no more than
    // that is copied; `received` was checked.
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), buffer, data.len());
        *received = data.len() as u32;
        os_error_to(os_error, code);
    }
    status
}

unsafe extern "C" fn devices_usb_reset(_: *mut c_void, handle: PcHandle, endpoint: u8, os_error: *mut u32) -> Status {
    let Ok(reply) = ask(host::DEVICES_USB_RESET, |call| {
        call.u64(handle).u8(endpoint);
    }) else {
        return ERROR;
    };
    let mut reply = Reader::new(&reply);
    let (Ok(status), Ok(code)) = (reply.i32(), reply.u32()) else {
        return ERROR;
    };
    // SAFETY: the plugin's own pointer, null or writable.
    unsafe { os_error_to(os_error, code) };
    status
}

unsafe extern "C" fn devices_usb_close(_: *mut c_void, handle: PcHandle) -> Status {
    status(host::DEVICES_USB_CLOSE, |request| {
        request.u64(handle);
    })
}

/// The tables the plugin calls through. They hold nothing but functions, so
/// one set serves every thread.
struct Tables {
    host: HostApiV1,
    window: WindowApiV1,
    settings: SettingsApiV1,
    features: FeaturesApiV1,
    tasks: TasksApiV1,
    storage: StorageApiV1,
    secrets: SecretsApiV1,
    messaging: MessagingApiV1,
    translation: TranslationApiV1,
    quests: QuestsApiV1,
    spotify: SpotifyApiV1,
    blocked_messages: BlockedMessagesApiV1,
    net: NetApiV1,
    desktop: DesktopApiV1,
    devices: DevicesApiV1,
    requests: RequestsApiV1,
    send: SendApiV1,
    client: ClientApiV1,
    expressions: ExpressionsApiV1,
    render: RenderApiV1,
    theme: ThemeApiV1,
    menus: MenusApiV1,
    events: EventsApiV1,
    commands: CommandsApiV1,
    header: HeaderApiV1,
    profiles: ProfilesApiV1,
    navigation: NavigationApiV1,
    presence: PresenceApiV1,
    sound: SoundApiV1,
    channels: ChannelsApiV1,
    chat: ChatApiV1,
    actions: ActionsApiV1,
    audio: AudioApiV1,
    account: AccountApiV1,
    member_list: MemberListApiV1,
    lists: ListsApiV1,
    uploads: UploadsApiV1,
    overlay: OverlayApiV1,
    shortcuts: ShortcutsApiV1,
    composer: ComposerApiV1,
}

// SAFETY: the tables are never written, and their context pointers are null.
unsafe impl Sync for Tables {}

impl Tables {
    fn table(&self, index: usize) -> *const c_void {
        match index {
            protocol::WINDOW => (&raw const self.window).cast(),
            protocol::SETTINGS => (&raw const self.settings).cast(),
            protocol::FEATURES => (&raw const self.features).cast(),
            protocol::TASKS => (&raw const self.tasks).cast(),
            protocol::STORAGE => (&raw const self.storage).cast(),
            protocol::SECRETS => (&raw const self.secrets).cast(),
            protocol::MESSAGING => (&raw const self.messaging).cast(),
            protocol::TRANSLATION => (&raw const self.translation).cast(),
            protocol::QUESTS => (&raw const self.quests).cast(),
            protocol::SPOTIFY => (&raw const self.spotify).cast(),
            protocol::BLOCKED_MESSAGES => (&raw const self.blocked_messages).cast(),
            protocol::NET => (&raw const self.net).cast(),
            protocol::DESKTOP => (&raw const self.desktop).cast(),
            protocol::DEVICES => (&raw const self.devices).cast(),
            protocol::REQUESTS => (&raw const self.requests).cast(),
            protocol::SEND => (&raw const self.send).cast(),
            protocol::CLIENT => (&raw const self.client).cast(),
            protocol::EXPRESSIONS => (&raw const self.expressions).cast(),
            protocol::RENDER => (&raw const self.render).cast(),
            protocol::THEME => (&raw const self.theme).cast(),
            protocol::MENUS => (&raw const self.menus).cast(),
            protocol::EVENTS => (&raw const self.events).cast(),
            protocol::COMMANDS => (&raw const self.commands).cast(),
            protocol::HEADER => (&raw const self.header).cast(),
            protocol::PROFILES => (&raw const self.profiles).cast(),
            protocol::NAVIGATION => (&raw const self.navigation).cast(),
            protocol::PRESENCE => (&raw const self.presence).cast(),
            protocol::SOUND => (&raw const self.sound).cast(),
            protocol::CHANNELS => (&raw const self.channels).cast(),
            protocol::CHAT => (&raw const self.chat).cast(),
            protocol::ACTIONS => (&raw const self.actions).cast(),
            protocol::AUDIO => (&raw const self.audio).cast(),
            protocol::ACCOUNT => (&raw const self.account).cast(),
            protocol::MEMBER_LIST => (&raw const self.member_list).cast(),
            protocol::LISTS => (&raw const self.lists).cast(),
            protocol::OVERLAY => (&raw const self.overlay).cast(),
            protocol::SHORTCUTS => (&raw const self.shortcuts).cast(),
            protocol::COMPOSER => (&raw const self.composer).cast(),
            protocol::UPLOADS => (&raw const self.uploads).cast(),
            _ => null(),
        }
    }
}

static TABLES: Tables = Tables {
    host: HostApiV1 {
        struct_size: size_of::<HostApiV1>() as u32,
        abi_version: ABI_VERSION,
        context: null_mut(),
        log,
        data_dir,
        get_interface,
    },
    window: WindowApiV1 {
        struct_size: size_of::<WindowApiV1>() as u32,
        version: WINDOW_INTERFACE_VERSION,
        context: null_mut(),
        set_border_color: window_set_border_color,
        reset_border_color: window_reset_border_color,
    },
    settings: SettingsApiV1 {
        struct_size: size_of::<SettingsApiV1>() as u32,
        version: SETTINGS_INTERFACE_VERSION,
        context: null_mut(),
        publish_page: settings_publish_page,
        set_items: settings_set_items,
        set_handler: settings_set_handler,
        set_composer: settings_set_composer,
        set_composer_menu: settings_set_composer_menu,
        set_composer_icon: settings_set_composer_icon,
        input_text: settings_input_text,
    },
    features: FeaturesApiV1 {
        struct_size: size_of::<FeaturesApiV1>() as u32,
        version: FEATURES_INTERFACE_VERSION,
        context: null_mut(),
        list: features_list,
        get: features_get,
    },
    tasks: TasksApiV1 {
        struct_size: size_of::<TasksApiV1>() as u32,
        version: TASKS_INTERFACE_VERSION,
        context: null_mut(),
        spawn: tasks_spawn,
        timer: tasks_timer,
        cancel: tasks_cancel,
    },
    storage: StorageApiV1 {
        struct_size: size_of::<StorageApiV1>() as u32,
        version: STORAGE_INTERFACE_VERSION,
        context: null_mut(),
        begin: storage_begin,
        get: storage_get,
        put: storage_put,
        delete_key: storage_delete_key,
        list_prefix: storage_list_prefix,
        commit: storage_commit,
        abort: storage_abort,
    },
    secrets: SecretsApiV1 {
        struct_size: size_of::<SecretsApiV1>() as u32,
        version: SECRETS_INTERFACE_VERSION,
        context: null_mut(),
        protect: secrets_protect,
        unprotect: secrets_unprotect,
    },
    messaging: MessagingApiV1 {
        struct_size: size_of::<MessagingApiV1>() as u32,
        version: MESSAGING_INTERFACE_VERSION,
        context: null_mut(),
        account: messaging_account,
        recipients: messaging_recipients,
        set_protected: messaging_set_protected,
        is_protected: messaging_is_protected,
        set_encryptor: messaging_set_encryptor,
        post: messaging_post,
        fetch: messaging_fetch,
        reveal: messaging_reveal,
        post_file: messaging_post_file,
        download_attachment: messaging_download_attachment,
        channel_info: messaging_channel_info,
        set_decryptor: messaging_set_decryptor,
        set_projector: messaging_set_projector,
        serve_media: messaging_serve_media,
        set_file_sealer: messaging_set_file_sealer,
        invalidate_projections: messaging_invalidate_projections,
        set_editor: messaging_set_editor,
        set_forwarder: messaging_set_forwarder,
        open_sealed: messaging_open_sealed,
        serve_opened: messaging_serve_opened,
        discard_opened: messaging_discard_opened,
        reproject: messaging_reproject,
        set_notification_preview: messaging_set_notification_preview,
        recipients_as: messaging_recipients_as,
        channel_info_as: messaging_channel_info_as,
        post_as: messaging_post_as,
        attachments: messaging_attachments,
        set_file_preparer: messaging_set_file_preparer,
        set_edit_sealer: messaging_set_edit_sealer,
    },
    translation: TranslationApiV1 {
        struct_size: size_of::<TranslationApiV1>() as u32,
        version: EXTENSION_INTERFACE_VERSION,
        context: null_mut(),
        set_handler: translation_set_handler,
        active: translation_active,
        finish: translation_finish,
    },
    quests: QuestsApiV1 {
        struct_size: size_of::<QuestsApiV1>() as u32,
        version: QUESTS_INTERFACE_VERSION,
        context: null_mut(),
        hide_bar: quests_hide_bar,
        account: quests_account,
        request: quests_request,
        configure: quests_configure,
        publish: quests_publish,
        notify: quests_notify,
    },
    spotify: SpotifyApiV1 {
        struct_size: size_of::<SpotifyApiV1>() as u32,
        version: SPOTIFY_INTERFACE_VERSION,
        context: null_mut(),
        configure: spotify_configure,
    },
    blocked_messages: BlockedMessagesApiV1 {
        struct_size: size_of::<BlockedMessagesApiV1>() as u32,
        version: BLOCKED_MESSAGES_INTERFACE_VERSION,
        context: null_mut(),
        configure: blocked_messages_configure,
    },
    net: NetApiV1 {
        struct_size: size_of::<NetApiV1>() as u32,
        version: NET_INTERFACE_VERSION,
        context: null_mut(),
        request: net_request,
    },
    desktop: DesktopApiV1 {
        struct_size: size_of::<DesktopApiV1>() as u32,
        version: DESKTOP_INTERFACE_VERSION,
        context: null_mut(),
        clipboard_text: desktop_clipboard_text,
        edit_file: desktop_edit_file,
        show: desktop_show,
        ask: desktop_ask,
        save_file: desktop_save_file,
        read_file: desktop_read_file,
        protect: desktop_protect,
        unprotect: desktop_unprotect,
        set_clipboard_text: desktop_set_clipboard_text,
        open_link: desktop_open_link,
        run: desktop_run,
        start: desktop_start,
        write: desktop_write,
        read: desktop_read,
        end: desktop_end,
        ask_permission: desktop_ask_permission,
        give_back: desktop_give_back,
    },
    devices: DevicesApiV1 {
        struct_size: size_of::<DevicesApiV1>() as u32,
        version: DEVICES_INTERFACE_VERSION,
        context: null_mut(),
        security_key: devices_security_key,
        usb_open: devices_usb_open,
        usb_describe: devices_usb_describe,
        usb_write: devices_usb_write,
        usb_read: devices_usb_read,
        usb_reset: devices_usb_reset,
        usb_close: devices_usb_close,
    },
    requests: RequestsApiV1 {
        struct_size: size_of::<RequestsApiV1>() as u32,
        version: REQUESTS_INTERFACE_VERSION,
        context: null_mut(),
        set_rules: requests_set_rules,
        set_flags: requests_set_flags,
    },
    send: SendApiV1 {
        struct_size: size_of::<SendApiV1>() as u32,
        version: SEND_INTERFACE_VERSION,
        context: null_mut(),
        set_hook: send_set_hook,
        insert_text: send_insert_text,
        set_ahead: send_set_ahead,
    },
    client: ClientApiV1 {
        struct_size: size_of::<ClientApiV1>() as u32,
        version: CLIENT_INTERFACE_VERSION,
        context: null_mut(),
        set: client_set,
        clear: client_clear,
    },
    menus: MenusApiV1 {
        struct_size: size_of::<MenusApiV1>() as u32,
        version: MENUS_INTERFACE_VERSION,
        context: null_mut(),
        set_items: menus_set_items,
        set_handler: menus_set_handler,
    },
    expressions: ExpressionsApiV1 {
        struct_size: size_of::<ExpressionsApiV1>() as u32,
        version: EXPRESSIONS_INTERFACE_VERSION,
        context: null_mut(),
        set_rules: expressions_set_rules,
        react: expressions_react,
        favorites: expressions_favorites,
        server: expressions_server,
    },
    render: RenderApiV1 {
        struct_size: size_of::<RenderApiV1>() as u32,
        version: RENDER_INTERFACE_VERSION,
        context: null_mut(),
        set_renderer: render_set_renderer,
        refresh: render_refresh,
    },
    theme: ThemeApiV1 {
        struct_size: size_of::<ThemeApiV1>() as u32,
        version: THEME_INTERFACE_VERSION,
        context: null_mut(),
        read: theme_read,
        select: theme_select,
        color: theme_color,
        set_layer: theme_set_layer,
    },
    events: EventsApiV1 {
        struct_size: size_of::<EventsApiV1>() as u32,
        version: EVENTS_INTERFACE_VERSION,
        context: null_mut(),
        subscribe: events_subscribe,
        notify: events_notify,
        lookup: events_lookup,
        list: events_list,
        set_notification_rules: events_set_notification_rules,
    },
    commands: CommandsApiV1 {
        struct_size: size_of::<CommandsApiV1>() as u32,
        version: COMMANDS_INTERFACE_VERSION,
        context: null_mut(),
        set: commands_set,
    },
    header: HeaderApiV1 {
        struct_size: size_of::<HeaderApiV1>() as u32,
        version: HEADER_INTERFACE_VERSION,
        context: null_mut(),
        set_decorator: header_set_decorator,
        refresh: header_refresh,
    },
    profiles: ProfilesApiV1 {
        struct_size: size_of::<ProfilesApiV1>() as u32,
        version: PROFILES_INTERFACE_VERSION,
        context: null_mut(),
        set_hook: profiles_set_hook,
        get: profiles_get,
    },
    navigation: NavigationApiV1 {
        struct_size: size_of::<NavigationApiV1>() as u32,
        version: NAVIGATION_INTERFACE_VERSION,
        context: null_mut(),
        current: navigation_current,
        watch: navigation_watch,
        set_start_channel: navigation_set_start_channel,
    },
    presence: PresenceApiV1 {
        struct_size: size_of::<PresenceApiV1>() as u32,
        version: PRESENCE_INTERFACE_VERSION,
        context: null_mut(),
        set_hook: presence_set_hook,
        refresh: presence_refresh,
        get: presence_get,
    },
    sound: SoundApiV1 {
        struct_size: size_of::<SoundApiV1>() as u32,
        version: SOUND_INTERFACE_VERSION,
        context: null_mut(),
        play: sound_play,
        stop: sound_stop,
        add_key_sound: sound_add_key_sound,
        clear_key_sounds: sound_clear_key_sounds,
    },
    channels: ChannelsApiV1 {
        struct_size: size_of::<ChannelsApiV1>() as u32,
        version: CHANNELS_INTERFACE_VERSION,
        context: null_mut(),
        guild: channels_guild,
        member: channels_member,
        guilds: channels_guilds,
        channel: channels_channel,
    },
    chat: ChatApiV1 {
        struct_size: size_of::<ChatApiV1>() as u32,
        version: CHAT_INTERFACE_VERSION,
        context: null_mut(),
        edit_message: chat_edit_message,
        jump: chat_jump,
        history: chat_history,
        search: chat_search,
        show_local: chat_show_local,
        update_local: chat_update_local,
        hide_local: chat_hide_local,
    },
    actions: ActionsApiV1 {
        struct_size: size_of::<ActionsApiV1>() as u32,
        version: ACTIONS_INTERFACE_VERSION,
        context: null_mut(),
        post: actions_post,
        pin: actions_pin,
        members: actions_members,
        friend_invites: actions_friend_invites,
        now_playing: actions_now_playing,
        request: actions_request,
    },
    member_list: MemberListApiV1 {
        struct_size: size_of::<MemberListApiV1>() as u32,
        version: MEMBER_LIST_INTERFACE_VERSION,
        context: null_mut(),
        set_decorator: member_list_set_decorator,
        refresh: member_list_refresh,
    },
    audio: AudioApiV1 {
        struct_size: size_of::<AudioApiV1>() as u32,
        version: AUDIO_INTERFACE_VERSION,
        context: null_mut(),
        set_sound: audio_set_sound,
        choose_file: audio_choose_file,
        use_sound: audio_use_sound,
    },
    uploads: UploadsApiV1 {
        struct_size: size_of::<UploadsApiV1>() as u32,
        version: UPLOADS_INTERFACE_VERSION,
        context: null_mut(),
        set_hook: uploads_set_hook,
    },
    account: AccountApiV1 {
        struct_size: size_of::<AccountApiV1>() as u32,
        version: ACCOUNT_INTERFACE_VERSION,
        context: null_mut(),
        sessions: account_sessions,
    },
    lists: ListsApiV1 {
        struct_size: size_of::<ListsApiV1>() as u32,
        version: LISTS_INTERFACE_VERSION,
        context: null_mut(),
        set_channel_namer: lists_set_channel_namer,
        refresh: lists_refresh,
    },
    overlay: OverlayApiV1 {
        struct_size: size_of::<OverlayApiV1>() as u32,
        version: OVERLAY_INTERFACE_VERSION,
        context: null_mut(),
        show: overlay_show,
        draw: overlay_draw,
        hide: overlay_hide,
        add_image: overlay_add_image,
        remove_image: overlay_remove_image,
        set_handler: overlay_set_handler,
        window: overlay_window,
    },
    shortcuts: ShortcutsApiV1 {
        struct_size: size_of::<ShortcutsApiV1>() as u32,
        version: SHORTCUTS_INTERFACE_VERSION,
        context: null_mut(),
        set: shortcuts_set,
        set_handler: shortcuts_set_handler,
    },
    composer: ComposerApiV1 {
        struct_size: size_of::<ComposerApiV1>() as u32,
        version: COMPOSER_INTERFACE_VERSION,
        context: null_mut(),
        set_handler: composer_set_handler,
        set_keys: composer_set_keys,
        edit: composer_edit,
        read: composer_read,
    },
};

/// What a callback wrote to the sink it was given, write by write.
#[derive(Default)]
struct Written(Vec<Vec<u8>>);

impl Written {
    unsafe extern "C" fn text(context: *mut c_void, value: PcStr) {
        // SAFETY: `context` is the `Written` the sink was made from, and
        // the plugin lends `value` for this call.
        unsafe {
            if let Ok(value) = value.as_str() {
                (*context.cast::<Self>()).0.push(value.as_bytes().to_vec());
            }
        }
    }

    unsafe extern "C" fn bytes(context: *mut c_void, value: PcBytes) {
        // SAFETY: as in `text`.
        unsafe {
            if let Ok(value) = value.as_slice() {
                (*context.cast::<Self>()).0.push(value.to_vec());
            }
        }
    }

    fn text_sink(&mut self) -> TextSinkV1 {
        TextSinkV1 { context: (&raw mut *self).cast(), write: Self::text }
    }

    fn bytes_sink(&mut self) -> BytesSinkV1 {
        BytesSinkV1 { context: (&raw mut *self).cast(), write: Self::bytes }
    }

    fn reply(&self, reply: &mut Writer) {
        reply.u32(self.0.len() as u32);
        for part in &self.0 {
            reply.bytes(part);
        }
    }
}

fn descriptor() -> Option<&'static PluginDescriptorV1> {
    let address = DESCRIPTOR.load(Ordering::Acquire);
    // SAFETY: the address was checked when `QUERY` stored it, and the DLL
    // it points into is never unloaded.
    (address != 0).then(|| unsafe { &*(address as *const PluginDescriptorV1) })
}

fn load(path: &str) -> Result<(), String> {
    let wide: Vec<u16> = Path::new(path).as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the path is NUL-terminated.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        // SAFETY: plain call.
        return Err(match unsafe { GetLastError() } {
            // A DLL the sandbox refuses to initialise: `user32` and
            // everything built on it.
            1114 => "it needs windows, input or drawing, which a plugin may only reach through the plugin API".into(),
            126 | 127 => "it needs a DLL that is not there".into(),
            code => format!("Windows error {code}"),
        });
    }
    MODULE.store(module, Ordering::Release);
    Ok(())
}

fn query(host_abi: u32, reply: &mut Writer) -> Result<(), String> {
    let module = MODULE.load(Ordering::Acquire);
    if module.is_null() {
        return Err("no DLL is loaded".into());
    }
    // SAFETY: the module is loaded and the name NUL-terminated.
    let Some(address) = (unsafe { GetProcAddress(module, QUERY_SYMBOL.as_ptr()) }) else {
        return Err("it does not export protoncord_plugin_query_v1".into());
    };
    // SAFETY: the export is required to have this signature.
    let query: QueryV1 = unsafe { transmute(address) };
    // SAFETY: the query is the first call into the plugin.
    let found = unsafe { query(host_abi) };
    if found.is_null() || !found.is_aligned() {
        return Err(format!("it does not support plugin API {}.{}", host_abi >> 16, host_abi & 0xffff));
    }
    // SAFETY: the size is read before anything it covers.
    let described = unsafe {
        if ((&raw const (*found).struct_size).read() as usize) < size_of::<PluginDescriptorV1>() {
            return Err("its descriptor is too small".into());
        }
        let has = |slot: *const usize| slot.read() != 0;
        if !(has((&raw const (*found).init).cast())
            && has((&raw const (*found).start).cast())
            && has((&raw const (*found).stop).cast())
            && has((&raw const (*found).destroy).cast()))
        {
            return Err("its descriptor is missing a function".into());
        }
        &*found
    };
    if (described.capabilities.is_null() && described.capability_count != 0) || described.capability_count > 256 {
        return Err("its descriptor's capabilities are not readable".into());
    }
    let invalid = |_| "its descriptor holds text that is not UTF-8".to_string();
    // SAFETY: the descriptor's strings are static in the plugin.
    unsafe {
        reply
            .u32(described.abi_version)
            .u32(described.flags)
            .str(described.id.as_str().map_err(invalid)?)
            .str(described.name.as_str().map_err(invalid)?)
            .str(described.version.as_str().map_err(invalid)?)
            .u32(described.capability_count);
        for index in 0..described.capability_count as usize {
            reply.str((*described.capabilities.add(index)).as_str().map_err(invalid)?);
        }
    }
    DESCRIPTOR.store(found as usize, Ordering::Release);
    Ok(())
}

/// Writes whether `result` succeeded, and why not.
fn outcome(result: Result<(), String>, reply: &mut Writer) {
    match result {
        Ok(()) => reply.u8(1),
        Err(error) => reply.u8(0).str(&error),
    };
}

/// Answers the host: lifecycle calls, and the callbacks the plugin
/// registered, each named by the addresses the plugin gave.
fn serve(method: u16, call: &mut Reader<'_>, reply: &mut Writer) -> Result<(), Malformed> {
    match method {
        plugin::SERVE => {
            let (read, write) = (call.u64()?, call.u64()?);
            // SAFETY: the host made both handles for this link alone.
            let link = unsafe { Link::from_handles(read, write) };
            let started = std::thread::Builder::new()
                .name("plugin-api".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    link.serve(HOST, &serve);
                })
                .is_ok();
            reply.u8(u8::from(started));
        }
        plugin::LOAD => outcome(load(call.str()?), reply),
        plugin::QUERY => {
            let host_abi = call.u32()?;
            let mut described = Writer::new();
            match query(host_abi, &mut described) {
                Ok(()) => {
                    reply.u8(1);
                    reply.0.extend_from_slice(described.payload());
                }
                Err(error) => {
                    reply.u8(0).str(&error);
                }
            }
        }
        plugin::INIT => {
            let status = descriptor().map_or(INVALID_STATE, |descriptor| {
                let mut instance = null_mut();
                // SAFETY: the descriptor's own function, given the host
                // table this process provides.
                let status = unsafe { (descriptor.init)(&TABLES.host, &mut instance) };
                INSTANCE.store(instance, Ordering::Release);
                if status == OK && instance.is_null() { ERROR } else { status }
            });
            reply.i32(status);
        }
        plugin::START | plugin::STOP => {
            let instance = INSTANCE.load(Ordering::Acquire);
            let status = match descriptor() {
                Some(descriptor) if !instance.is_null() => {
                    let run = if method == plugin::START { descriptor.start } else { descriptor.stop };
                    // SAFETY: the instance came from this descriptor's `init`.
                    unsafe { run(instance) }
                }
                _ => INVALID_STATE,
            };
            reply.i32(status);
            if method == plugin::START && status == OK {
                // Trim cold one-time startup pages out of this plugin process's
                // working set once initialization has finished.
                // SAFETY: `GetCurrentProcess()` always allows trimming our own
                // working set with `(-1, -1)`.
                unsafe {
                    SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
                }
            }
        }
        plugin::DESTROY => {
            let instance = INSTANCE.swap(null_mut(), Ordering::AcqRel);
            if let Some(descriptor) = descriptor()
                && !instance.is_null()
            {
                // SAFETY: the instance came from this descriptor's `init`
                // and is destroyed once.
                unsafe { (descriptor.destroy)(instance) };
            }
        }
        plugin::TASK => {
            let (task, user, op) = (call.u64()?, call.u64()?, call.u64()?);
            // SAFETY: the address is the task the plugin registered, sent
            // back unchanged by the host.
            let status = unsafe { transmute::<usize, TaskFn>(task as usize)(user as *mut c_void, op) };
            reply.i32(status);
        }
        plugin::DROP => {
            let (drop_user, user) = (call.u64()?, call.u64()?);
            // SAFETY: as for a task.
            unsafe { transmute::<usize, DropFn>(drop_user as usize)(user as *mut c_void) };
        }
        plugin::UI_EVENT => {
            let (handler, user) = (call.u64()?, call.u64()?);
            let (id, channel, value) = (call.str()?, call.u64()?, call.u8()?);
            // SAFETY: as for a task; the ID is lent for the call.
            unsafe {
                transmute::<usize, UiEventFn>(handler as usize)(
                    user as *mut c_void,
                    PcStr::from_borrowed(id),
                    channel,
                    value,
                )
            };
        }
        plugin::MENU_CLICK => {
            let (handler, user) = (call.u64()?, call.u64()?);
            let (menu, item, target) = (call.u32()?, call.str()?, call.str()?);
            // SAFETY: as for a task; the text is lent for the call.
            unsafe {
                transmute::<usize, MenuClickFn>(handler as usize)(
                    user as *mut c_void,
                    menu,
                    PcStr::from_borrowed(item),
                    PcStr::from_borrowed(target),
                )
            };
        }
        plugin::EVENT => {
            let (handler, user) = (call.u64()?, call.u64()?);
            let (kind, account, channel, guild) = (call.u32()?, call.u64()?, call.u64()?, call.u64()?);
            let (author, message, flags) = (call.u64()?, call.u64()?, call.u32()?);
            let (text, previous, json) = (call.str()?, call.str()?, call.str()?);
            let event = EventV1 {
                struct_size: size_of::<EventV1>() as u32,
                kind,
                account,
                channel,
                guild,
                user: author,
                message,
                flags,
                reserved: 0,
                text: PcStr::from_borrowed(text),
                previous: PcStr::from_borrowed(previous),
                json: PcStr::from_borrowed(json),
            };
            // SAFETY: as for a task; the event and its texts live for the call.
            let status = unsafe { transmute::<usize, EventFn>(handler as usize)(user as *mut c_void, &event) };
            reply.i32(status);
        }
        plugin::ENCRYPT => {
            let (encrypt, user) = (call.u64()?, call.u64()?);
            let (account, channel, message) = (call.u64()?, call.u64()?, call.str()?);
            let mut written = Written::default();
            let sink = written.text_sink();
            // SAFETY: as for a task; the text and sink live for the call.
            let done = unsafe {
                transmute::<usize, EncryptFn>(encrypt as usize)(
                    user as *mut c_void,
                    account,
                    channel,
                    PcStr::from_borrowed(message),
                    &sink,
                )
            };
            reply.u8(done);
            written.reply(reply);
        }
        plugin::DECRYPT => {
            let (decrypt, user) = (call.u64()?, call.u64()?);
            let (hint, message) = (call.u64()?, call.str()?);
            let mut written = Written::default();
            let sink = written.text_sink();
            // SAFETY: as for a task; the text and sink live for the call.
            let done = unsafe {
                transmute::<usize, DecryptFn>(decrypt as usize)(
                    user as *mut c_void,
                    hint,
                    PcStr::from_borrowed(message),
                    &sink,
                )
            };
            reply.u8(done);
            written.reply(reply);
        }
        plugin::REWRITE => {
            let (rewrite, user) = (call.u64()?, call.u64()?);
            let (first, second, third, message) = (call.u64()?, call.u64()?, call.u64()?, call.str()?);
            let mut written = Written::default();
            let sink = written.text_sink();
            // SAFETY: as for a task; the text and sink live for the call.
            // `EditFn`, `ProjectFn`, `RenderFn` and `ProfileHookFn` are one
            // signature.
            let done = unsafe {
                transmute::<usize, EditFn>(rewrite as usize)(
                    user as *mut c_void,
                    first,
                    second,
                    third,
                    PcStr::from_borrowed(message),
                    &sink,
                )
            };
            reply.u8(done);
            written.reply(reply);
        }
        plugin::NOTIFICATION_PREVIEW => {
            let (preview, user) = (call.u64()?, call.u64()?);
            let (account, channel, message, author) = (call.u64()?, call.u64()?, call.u64()?, call.u64()?);
            let envelope = call.str()?;
            let mut written = Written::default();
            let sink = written.text_sink();
            // SAFETY: as for a task. The envelope and sink live for the call.
            let done = unsafe {
                transmute::<usize, NotificationPreviewFn>(preview as usize)(
                    user as *mut c_void,
                    account,
                    channel,
                    message,
                    author,
                    PcStr::from_borrowed(envelope),
                    &sink,
                )
            };
            reply.u8(done);
            written.reply(reply);
        }
        plugin::NAVIGATION_OPENED => {
            let (handler, user, channel) = (call.u64()?, call.u64()?, call.u64()?);
            // SAFETY: as for a task.
            let status = unsafe { transmute::<usize, NavigationFn>(handler as usize)(user as *mut c_void, channel) };
            reply.i32(status);
        }
        plugin::PRESENCE => {
            let (hook, user) = (call.u64()?, call.u64()?);
            let (account, presence) = (call.u64()?, call.str()?);
            let mut written = Written::default();
            let sink = written.text_sink();
            // SAFETY: as for a task; the text and sink live for the call.
            let done = unsafe {
                transmute::<usize, PresenceHookFn>(hook as usize)(
                    user as *mut c_void,
                    account,
                    PcStr::from_borrowed(presence),
                    &sink,
                )
            };
            reply.u8(done);
            written.reply(reply);
        }
        plugin::COMMAND => {
            let (run, user) = (call.u64()?, call.u64()?);
            let (channel, name, options) = (call.u64()?, call.str()?, call.str()?);
            let mut written = Written::default();
            let sink = written.text_sink();
            // SAFETY: as for a task; the texts and sink live for the call.
            let answer = unsafe {
                transmute::<usize, CommandFn>(run as usize)(
                    user as *mut c_void,
                    channel,
                    PcStr::from_borrowed(name),
                    PcStr::from_borrowed(options),
                    &sink,
                )
            };
            reply.u8(answer);
            written.reply(reply);
        }
        plugin::UPLOAD => {
            let (hook, user) = (call.u64()?, call.u64()?);
            let (account, channel) = (call.u64()?, call.u64()?);
            let file = PcFileV1 {
                name: PcStr::from_borrowed(call.str()?),
                mime: PcStr::from_borrowed(call.str()?),
                data: PcBytes::from_borrowed(call.bytes()?),
                spoiler: call.u8()?,
            };
            let (mut names, mut blobs) = (Written::default(), Written::default());
            let (name_sink, blob_sink) = (names.text_sink(), blobs.bytes_sink());
            // SAFETY: as for a task; everything lent lives for the call.
            let answer = unsafe {
                transmute::<usize, UploadHookFn>(hook as usize)(
                    user as *mut c_void,
                    account,
                    channel,
                    &file,
                    &name_sink,
                    &blob_sink,
                )
            };
            reply.u8(answer);
            names.reply(reply);
            blobs.reply(reply);
        }
        plugin::SEAL_FILES => {
            let (seal, user) = (call.u64()?, call.u64()?);
            let (account, channel, message) = (call.u64()?, call.u64()?, call.str()?);
            let count = call.count(13)?;
            let mut files = Vec::with_capacity(count);
            for _ in 0..count {
                files.push(PcFileV1 {
                    name: PcStr::from_borrowed(call.str()?),
                    mime: PcStr::from_borrowed(call.str()?),
                    data: PcBytes::from_borrowed(call.bytes()?),
                    spoiler: call.u8()?,
                });
            }
            let (mut names, mut blobs) = (Written::default(), Written::default());
            let (name_sink, blob_sink) = (names.text_sink(), blobs.bytes_sink());
            // SAFETY: as for a task; everything lent lives for the call.
            let done = unsafe {
                transmute::<usize, SealFilesFn>(seal as usize)(
                    user as *mut c_void,
                    account,
                    channel,
                    PcStr::from_borrowed(message),
                    files.as_ptr(),
                    files.len(),
                    &name_sink,
                    &blob_sink,
                )
            };
            reply.u8(done);
            names.reply(reply);
            blobs.reply(reply);
        }
        plugin::FORWARD => {
            let (forward, user) = (call.u64()?, call.u64()?);
            let (account, destination, source) = (call.u64()?, call.u64()?, call.str()?);
            let (mut names, mut blobs) = (Written::default(), Written::default());
            let (name_sink, blob_sink) = (names.text_sink(), blobs.bytes_sink());
            // SAFETY: as for a task; everything lent lives for the call.
            let done = unsafe {
                transmute::<usize, ForwardFn>(forward as usize)(
                    user as *mut c_void,
                    account,
                    destination,
                    PcStr::from_borrowed(source),
                    &name_sink,
                    &blob_sink,
                )
            };
            reply.u8(done);
            names.reply(reply);
            blobs.reply(reply);
        }
        plugin::SEAL_EDIT => {
            let (seal, user) = (call.u64()?, call.u64()?);
            let (account, channel, message, text) = (call.u64()?, call.u64()?, call.u64()?, call.str()?);
            let (mut names, mut blobs) = (Written::default(), Written::default());
            let (name_sink, blob_sink) = (names.text_sink(), blobs.bytes_sink());
            // SAFETY: as for a task; everything lent lives for the call.
            let done = unsafe {
                transmute::<usize, SealEditFn>(seal as usize)(
                    user as *mut c_void,
                    account,
                    channel,
                    message,
                    PcStr::from_borrowed(text),
                    &name_sink,
                    &blob_sink,
                )
            };
            reply.u8(done);
            names.reply(reply);
            blobs.reply(reply);
        }
        plugin::TRANSLATE => {
            let (translate, user) = (call.u64()?, call.u64()?);
            let (op, message) = (call.u64()?, call.str()?);
            // SAFETY: as for a task; the text is lent for the call.
            let status = unsafe {
                transmute::<usize, TranslateFn>(translate as usize)(
                    user as *mut c_void,
                    op,
                    PcStr::from_borrowed(message),
                )
            };
            reply.i32(status);
        }
        plugin::ACTIVE => {
            // Asked on the thread that is waiting on the dialog, which is
            // the one that said what to ask.
            let still = ACTIVE.get().is_none_or(|(active, user)| {
                // SAFETY: the plugin lent both for the call it is waiting in.
                unsafe { active(user as *mut c_void) != 0 }
            });
            reply.u8(u8::from(still));
        }
        _ => return Err(Malformed),
    }
    Ok(())
}

/// Runs the plugin process: answers the host on the link it was started
/// with until the host goes away.
///
/// # Safety
/// The four handles must be the two links the host passed this process.
pub unsafe fn run(to_plugin: (u64, u64), to_host: (u64, u64)) {
    // SAFETY: guaranteed by the caller.
    let (serving, control) = unsafe {
        (Link::from_handles(to_plugin.0, to_plugin.1), Link::from_handles(to_host.0, to_host.1))
    };
    *CONTROL.lock().unwrap_or_else(PoisonError::into_inner) = Some(control);
    serving.serve(HOST, &serve);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_preview_preserves_every_id_and_can_decline() {
        unsafe extern "C" fn preview(
            _: *mut c_void,
            account: u64,
            channel: u64,
            message: u64,
            author: u64,
            envelope: PcStr,
            sink: *const TextSinkV1,
        ) -> u8 {
            // SAFETY: serve lends the envelope and text sink for this call.
            if (account, channel, message, author) != (1, 2, 3, 4) || unsafe { envelope.as_str() } != Ok("PCEM3:test") {
                return 0;
            }
            unsafe { ((*sink).write)((*sink).context, PcStr::from_static("hello")) };
            1
        }

        for (author, expected) in [(4, 1), (5, 0)] {
            let mut request = Writer::new();
            request.u64(preview as NotificationPreviewFn as usize as u64).u64(0);
            request.u64(1).u64(2).u64(3).u64(author).str("PCEM3:test");
            let mut reply = Writer::new();
            serve(
                plugin::NOTIFICATION_PREVIEW,
                &mut Reader::new(request.payload()),
                &mut reply,
            )
            .unwrap();
            let mut reply = Reader::new(reply.payload());
            assert_eq!(reply.u8(), Ok(expected));
            assert_eq!(reply.u32(), Ok(u32::from(expected)));
            if expected == 1 {
                assert_eq!(reply.str(), Ok("hello"));
            }
        }
    }
}
